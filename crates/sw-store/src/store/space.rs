//! Space reservation, bounded reclaim and age/space retention.
use super::*;

impl Access<'_> {
    pub(super) fn book(&mut self, n: u64, id: i64, path: Option<&PathBuf>) -> Result<()> {
        self.with(|core| {
            if let Some(path) = path {
                ensure!(
                    core.active.get(&id) == Some(path),
                    "segment already reconciled"
                );
            }
            core.update_rate(n);
            core.reservations.insert(id, n);
            Ok(())
        })
    }
    pub(super) fn retry(&mut self, n: u64, id: i64, error: &io::Error) -> Result<()> {
        self.with(|core| {
            core.stats.write_retries += 1;
            core.stats.enospc += u64::from(error.kind() == io::ErrorKind::StorageFull);
            Ok(())
        })?;
        if matches!(
            error.kind(),
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
        ) {
            self.reserve(n, id, true)?;
        }
        Ok(())
    }
    pub(super) fn write_media(
        &mut self,
        n: u64,
        id: i64,
        mut write: impl FnMut() -> io::Result<()>,
    ) -> Result<()> {
        self.book(n, id, None)?;
        if let Err(error) = write() {
            let retry = self.retry(n, id, &error).and_then(|_| Ok(write()?));
            if retry.is_err() {
                self.with(|core| {
                    core.reservations.remove(&id);
                    Ok(())
                })?;
            }
            retry?;
            self.with(|core| {
                core.stats.successful_write_retries += 1;
                Ok(())
            })?;
        }
        Ok(())
    }
    pub(super) fn reserve(&mut self, n: u64, current: i64, mut forced: bool) -> Result<()> {
        #[cfg(test)]
        super::holds::tag("setup");
        let (cfg, pruner, cap, location_deleted) = self.with(|c| {
            Ok((
                c.config.clone(),
                c.prune.clone(),
                c.quota_bytes,
                c.deleted.clone(),
            ))
        })?;
        let root = cfg.root.clone();
        let _pruning = pruner.lock().map_err(|_| Error::State("pruner poisoned"))?;
        let (mut free, total) = cfg.volume_space()?;
        #[cfg(test)]
        super::holds::tag("targets");
        let (target, desired, age_cutoff) = self.with(|core| {
            core.stats.volume_bytes = total;

            core.stats.min_available_bytes = Some(
                core.stats
                    .min_available_bytes
                    .map_or(free, |old| old.min(free)),
            );
            let other_writes: u64 = core
                .reservations
                .iter()
                .filter(|(id, _)| **id != current)
                .map(|(_, n)| *n)
                .sum();
            let needed = n.saturating_add(other_writes);
            let desired = core
                .stats
                .reserve_bytes
                .max(core.configured_reserve)
                .saturating_add(needed);
            let target = crate::retention::attainable_target(
                desired,
                free,
                core.total,
                core.stats.recent_peak_bytes_per_second,
                n,
            );
            core.stats.attainable_free_target_bytes = target;
            let due = Instant::now() >= core.next_age_check;
            let age_cutoff = if due {
                core.next_age_check = Instant::now() + Duration::from_secs(30);
                core.has_limits()?
                    .then(|| OffsetDateTime::now_utc().unix_timestamp() * 1_000_000)
            } else {
                None
            };
            Ok((target, desired, age_cutoff))
        })?;
        let mut deleted = 0;
        // Bound a maintenance pass, including its cascading per-frame deletes.
        while deleted < 8 {
            #[cfg(test)]
            super::holds::tag("choose");
            let candidate = self.with(|core| {
                if core
                    .recovery_stop
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    return Ok(None);
                }
                let reserved: u64 = core
                    .reservations
                    .iter()
                    .filter(|(id, _)| **id != current)
                    .map(|(_, n)| n)
                    .sum();
                let over_cap =
                    cap.is_some_and(|c| core.total.saturating_add(n).saturating_add(reserved) > c);
                let pressure = free < target && !core.reclaim.waiting(free, Instant::now());
                if !forced && !pressure && !over_cap && age_cutoff.is_none() {
                    // A removing stream's rows are a reason for a pass by themselves, and then only they go.
                    return Ok(core.oldest_removing(current)?.map(|v| (v, false)));
                }
                let expires = if forced || pressure || over_cap {
                    None
                } else {
                    age_cutoff
                };
                let candidate = core.oldest_sealed(current, expires)?;
                Ok(candidate.map(|v| (v, pressure && !over_cap && !forced)))
            })?;
            let Some(((id, rel, size, _), observe)) = candidate else {
                break;
            };
            let path = root.join(&rel);
            #[cfg(test)]
            super::holds::tag("mark");
            let sounds = self.with(|core| {
                core.batch()?;
                core.db.execute(
                    "UPDATE segments SET clean=0 WHERE id=? AND path=?",
                    params![id, rel],
                )?;
                let sounds = core.release_sounds(&rel)?;
                core.commit()?;
                Ok(sounds)
            })?;
            #[cfg(test)]
            crate::tests::hold_operation(&root, "prune")?;
            // The sound first, so that no segment is ever gone with its sound still there.
            let removed = self
                .prune_sounds(&cfg, &location_deleted, &sounds)
                .and_then(|()| {
                    match cfg.remove_segment(std::path::Path::new(&rel), &location_deleted) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound && cfg.online() => Ok(()),
                        result => Ok(result?),
                    }
                });
            if let Err(e) = removed {
                self.with(|s| {
                    s.rescan_requested
                        .store(true, std::sync::atomic::Ordering::Release);
                    Ok(())
                })?;
                return Err(e);
            }
            #[cfg(test)]
            if root.join("pause-after-unlink").exists() {
                std::fs::write(root.join("unlinked"), [])?;
                loop {
                    std::thread::park();
                }
            }
            let before = free;
            #[cfg(test)]
            super::holds::tag("delete");
            let late = self.with(|core| {
                core.batch()?;
                let late = core.release_sounds(&rel)?;
                core.dirty.insert(path);
                if core.db.execute(
                    "DELETE FROM segments WHERE id=? AND path=?",
                    params![id, rel],
                )? > 0
                {
                    core.total = core.total.saturating_sub(size);
                    core.stats.evictions += 1;
                }
                core.commit()?;
                Ok(late)
            })?;
            // Sound that was still on its way into a file when its segment was chosen.
            if let Err(e) = self.prune_sounds(&cfg, &location_deleted, &late) {
                eprintln!("sound of a pruned segment goes at the next start: {e}");
            }
            #[cfg(test)]
            super::holds::released(size);
            free = cfg.volume_space()?.0;
            #[cfg(test)]
            super::holds::tag("observe");
            self.with(|core| {
                if observe && core.reclaim.observe(before, free, size, Instant::now()) {
                    core.stats.reclaim_delays += 1;
                }
                Ok(())
            })?;
            forced = false;
            deleted += 1;
        }
        #[cfg(test)]
        super::holds::tag("final");
        self.with(|core| {
            if age_cutoff.is_some() && deleted == 8 {
                core.next_age_check = Instant::now();
            }
            core.low_space = free < desired;
            if core.low_space {
                core.stats.short_reserve_checks += 1;
            }
            Ok(())
        })
    }
}
/// Test builds only (`test-fixtures`): while the file `SW_TEST_ARCHIVE_HOLD` names exists, the maintenance pass holds
/// the archive's lock, as a writer held up inside the archive would. A release build has neither
/// this nor its call.
#[cfg(feature = "test-fixtures")]
fn hold() {
    if let Some(hold) = std::env::var_os("SW_TEST_ARCHIVE_HOLD") {
        while std::path::Path::new(&hold).exists() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

pub fn maintain(core: &std::sync::Mutex<Store>) -> Result<()> {
    let mut a = Access(core);
    a.with(|c| {
        c.update_rate(0);
        c.saved_rate.add(c.started.elapsed().as_secs(), 0);
        #[cfg(feature = "test-fixtures")]
        hold();
        Ok(())
    })?;
    let reserved = a.reserve(0, -1, false);
    a.with(Store::commit_tick)?;
    reserved
}
