//! Interruptible startup and remount checks.
use super::*;

pub enum ScanRequest {
    Retry,
    /// The volume came back (or the index asked for a fresh listing): a check asked for under this generation
    /// ([`Checks::ask`]).
    Remounted(u64),
}
/// Runs the startup check, which covers the ask made at open (generation `opened`), then each check the ticks ask
/// for. A check acknowledges only the generations it covers: a remount asked before the startup check began is still
/// owed when the startup check finishes, until its own check has run.
pub fn check_on_ticks(
    checker: &std::sync::Mutex<Store>,
    mut heads: index::Heads,
    opened: u64,
    stop: &std::sync::atomic::AtomicBool,
    checks: &Checks,
    ticks: std::sync::mpsc::Receiver<ScanRequest>,
) -> Result<()> {
    let mut pending = true;
    let mut covers = opened;
    let mut reseed = false;
    let mut format_after = 0;
    // A test holds the startup check back while this file exists.
    #[cfg(any(test, feature = "test-fixtures"))]
    {
        let root = checker
            .lock()
            .map_err(|_| Error::State("archive lock poisoned"))?
            .config
            .root
            .clone();
        while root.join("fixture-hold-recovery").is_file()
            && !stop.load(std::sync::atomic::Ordering::Relaxed)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        if pending {
            let result = (|| {
                if reseed {
                    let mut store = checker
                        .lock()
                        .map_err(|_| Error::State("archive lock poisoned"))?;
                    store.commit()?;
                    heads = store.start_recent_scan()?;
                    store.stats.recovery_days_listed.clear();
                    reseed = false;
                }
                reconcile_from(checker, &heads)
            })();
            match result {
                Ok(()) => {
                    pending = false;
                    checks.finished(covers);
                    checker
                        .lock()
                        .map_err(|_| Error::State("archive lock poisoned"))?
                        .check_failing = false;
                }
                Err(_) if stop.load(std::sync::atomic::Ordering::Relaxed) => return Ok(()),
                Err(e) => {
                    eprintln!("archive check will retry: {e}");
                    let mut store = checker
                        .lock()
                        .map_err(|_| Error::State("archive lock poisoned"))?;
                    store.stats.storage_errors += 1;
                    store.check_failing = true;
                }
            }
        }
        // Run small, interruptible migration batches on the recovery worker. A
        // periodic retry revisits unreadable legacy files without delaying ingest.
        let more = if !pending {
            backfill_formats(checker, &mut format_after, stop).unwrap_or_else(|e| {
                eprintln!("archive format backfill deferred: {e}");
                false
            })
        } else {
            false
        };
        let tick = if more {
            match ticks.recv_timeout(Duration::from_millis(100)) {
                Ok(t) => Some(t),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
            }
        } else {
            ticks.recv().ok()
        };
        match tick {
            None => return Ok(()),
            Some(ScanRequest::Retry) => {
                if !more {
                    format_after = 0;
                }
            }
            Some(ScanRequest::Remounted(generation)) => {
                covers = covers.max(generation);
                format_after = 0;
                reseed = true;
                pending = true;
            }
        }
    }
}
fn backfill_formats(
    core: &std::sync::Mutex<Store>,
    after: &mut i64,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<bool> {
    let mut access = Access(core);
    let (cfg,rows)=access.with(|s|{
        let mut q=s.db.prepare_cached("SELECT id,path FROM segments WHERE format_id IS NULL AND end_us IS NOT NULL AND id>? ORDER BY id LIMIT 32")?;
        let rows=q.query_map([*after],|r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((s.config.clone(),rows))
    })?;
    let more = rows.len() == 32;
    for (id, path) in rows {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(false);
        }
        if let Ok(mut file) = cfg.open_segment(std::path::Path::new(&path), false)
            && let Ok(init) = crate::mp4::read_init(&mut file)
        {
            access.with(|s| s.cache_format(&path, &init))?;
        }
        *after = id;
    }
    Ok(more)
}
impl Store {
    pub(crate) fn cache_format(&mut self, path: &str, init: &[u8]) -> Result<()> {
        self.batch()?;
        let id = index::intern_format(&self.db, init)?;
        self.db.execute(
            "UPDATE segments SET format_id=? WHERE path=? AND format_id IS NULL",
            params![id, path],
        )?;
        Ok(())
    }
}
pub fn reconcile_from(core: &std::sync::Mutex<Store>, heads: &index::Heads) -> Result<()> {
    let mut access = Access(core);
    let (cfg, stop, examined) = access.with(|s| {
        Ok((
            s.config.clone(),
            s.recovery_stop.clone(),
            s.examined.clone(),
        ))
    })?;
    let online = || -> Result<()> {
        ensure!(
            !stop.load(std::sync::atomic::Ordering::Relaxed),
            "archive check interrupted"
        );
        ensure!(cfg.online(), "recording volume is offline");
        Ok(())
    };
    online()?;
    let disk = index::disk_streams(&cfg)?;
    let (streams, full) = access.with(|s| {
        s.commit()?;
        let tx = s.db.transaction()?;
        // `walk` is 1 for a full walk whose streams have not been listed yet, 2 once they have, 0 with none to do.
        let walk = tx.query_row("SELECT walk FROM recovery", [], |r| r.get::<_, i64>(0))?;
        for name in disk {
            if walk == 1 {
                // Every stream found has older footage to list, whatever rows live ingest has added since the
                // index was rebuilt.
                tx.execute(
                    "INSERT OR IGNORE INTO pending_floors VALUES(?1,NULL)",
                    [name],
                )?;
            } else {
                tx.execute(
                    "INSERT OR IGNORE INTO pending_floors SELECT ?1,NULL
                     WHERE NOT EXISTS(SELECT 1 FROM segments WHERE stream=?1)",
                    [name],
                )?;
            }
        }
        if walk == 1 {
            // Listed: a retry keeps the pending streams and does not list those already done again.
            tx.execute("UPDATE recovery SET walk=2", [])?;
        }
        let streams = tx
            .prepare("SELECT stream,wall FROM pending_floors ORDER BY stream")?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let full = walk != 0;
        tx.commit()?;
        Ok((streams, full))
    })?;
    let mut incomplete = false;
    for (stream, floor) in streams {
        online()?;
        let db = index::reader(&cfg.index)?;
        let scan = match index::stream_check(
            &db,
            &cfg.root,
            &stream,
            if full { None } else { floor },
            &stop,
            &examined,
        ) {
            Ok(scan) => scan,
            Err(e @ (Error::Io(_) | Error::State(_))) => {
                online()?;
                eprintln!("retry archive listing for {stream}: {e}");
                incomplete = true;
                continue;
            }
            Err(e) => return Err(e),
        };
        let newest =
            index::newest_files(&db, &cfg.root, &stream, heads.get(&stream).copied(), &stop)?;
        drop(db);
        let paths: std::collections::BTreeSet<_> = scan
            .paths
            .into_iter()
            .chain(newest.iter().cloned())
            .collect();
        let mut unread = false;
        // The sound of the newest files is read through as they are: a power cut may have left a file as long as it was.
        let mut sounds: std::collections::BTreeMap<_, _> =
            scan.sounds.into_iter().map(|path| (path, false)).collect();
        for path in access.sounds_beside(&newest)? {
            sounds.insert(path, true);
        }
        for path in paths {
            online()?;
            if let Err(error) = access.recover_one(path.clone(), newest.contains(&path)) {
                online()?;
                // A mount can still expose its cached marker after the device disconnects.
                if let Error::Io(io) = &error {
                    if matches!(
                        io.kind(),
                        io::ErrorKind::NotConnected
                            | io::ErrorKind::NetworkDown
                            | io::ErrorKind::StaleNetworkFileHandle
                    ) {
                        return Err(error);
                    }
                    cfg.volume_space()?;
                }
                if matches!(error, Error::Database(_)) {
                    return Err(error);
                }
                // A file that could not be read this time (permission denied, an I/O error) may hold footage older
                // than any listed: the stream's check stays open and is tried again.
                if retryable(&error) {
                    eprintln!(
                        "archive file not read yet {}: {error}; its stream is checked again",
                        path.display()
                    );
                    unread = true;
                    continue;
                }
                eprintln!("archive file skipped {}: {error}", path.display());
                access.with(|s| {
                    s.stats.recovery_files_skipped += 1;
                    Ok(())
                })?;
            }
        }
        // After the pictures: sound goes where its segment went.
        for (path, force) in sounds {
            online()?;
            unread |= !access.recover_sound_or_later(&path, force)?;
        }
        online()?;
        if unread {
            incomplete = true;
            continue;
        }
        access.with(|s| {
            s.db.execute("DELETE FROM pending_floors WHERE stream=?", [&stream])?;
            s.stats.recovery_days_listed.insert(stream, scan.days);
            Ok(())
        })?;
    }
    online()?;
    ensure!(!incomplete, "one or more stream listings failed");
    // What was just found out about the pictures has to be in the index for that.
    access.with(Store::commit)?;
    let lone = index::lone_sounds(&index::reader(&cfg.index)?)?;
    for path in lone {
        online()?;
        access.recover_sound_or_later(&cfg.root.join(path), false)?;
    }
    access.with(|s| {
        s.db.execute("UPDATE recovery SET walk=0", [])?;
        s.commit()
    })
}

/// An error that may not recur: reading a file or directory failed (permission denied, an I/O error), as opposed to
/// it not being there, not being a directory, or holding damaged or foreign content.
pub(crate) fn retryable(error: &Error) -> bool {
    matches!(error, Error::Io(io) if !matches!(
        io.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::InvalidData
    ))
}

impl Access<'_> {
    /// Looks at a file of sound. False when it couldn't be read this time and is looked at again.
    fn recover_sound_or_later(&mut self, path: &std::path::Path, force: bool) -> Result<bool> {
        // Its segment isn't pruned meanwhile, which would find the file gone and take it for deleted.
        let (root, prune) = self.with(|s| Ok((s.config.root.clone(), s.prune.clone())))?;
        let video = (path.strip_prefix(&root)?.to_str()).and_then(sound::video);
        {
            let _guard = prune.lock().map_err(|_| Error::State("pruner poisoned"))?;
            self.with(|s| {
                s.recovering = video;
                Ok(())
            })?;
        }
        let result = self.recover_sound(path, force);
        self.with(|s| {
            s.recovering = None;
            Ok(())
        })?;
        match result {
            Ok(()) => Ok(true),
            Err(error @ Error::Database(_)) => Err(error),
            Err(error) => {
                eprintln!("sound not looked at {}: {error}", path.display());
                Ok(!retryable(&error))
            }
        }
    }
    fn recover_one(&mut self, path: PathBuf, force: bool) -> Result<()> {
        // Claim only this file while reading it. Pruning and other lanes keep running.
        let (root, prune) = self.with(|s| Ok((s.config.root.clone(), s.prune.clone())))?;
        let rel = path
            .strip_prefix(&root)?
            .to_str()
            .ok_or(Error::State("invalid archive path"))?
            .to_owned();
        {
            let _guard = prune.lock().map_err(|_| Error::State("pruner poisoned"))?;
            self.with(|s| {
                s.recovering = Some(rel);
                Ok(())
            })?;
        }
        let result = self.recover_claimed(path, force);
        self.with(|s| {
            s.recovering = None;
            Ok(())
        })?;
        result
    }
    fn recover_claimed(&mut self, path: PathBuf, force: bool) -> Result<()> {
        let (cfg, stop, deleted, gate) = self.with(|s| {
            Ok((
                s.config.clone(),
                s.recovery_stop.clone(),
                s.deleted.clone(),
                s.gate.clone(),
            ))
        })?;
        let root = cfg.root.clone();
        ensure!(cfg.online(), "recording volume is offline");
        let rel = path
            .strip_prefix(&root)?
            .to_str()
            .ok_or(Error::State("invalid path"))?;
        let (active, old) =
            self.with(|s| Ok((s.owns_path(&path), index::segment_state(&s.db, rel)?)))?;
        if active {
            return Ok(());
        }
        // An append from before a failed commit may still be writing this file: wait for it here,
        // outside the coordinator.
        gate.settle()?;
        crate::volume::check_directories(
            &root,
            path.parent()
                .ok_or(Error::State("missing archive parent"))?,
        )?;
        let metadata = match path.symlink_metadata() {
            Ok(m) => Some(m),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let scan = if let Some(metadata) = metadata {
            ensure!(metadata.is_file(), "expected a regular recording file");
            let len = metadata.len();
            let trusted = old.is_some_and(|(_, size, clean)| clean && size == len && len > 0);
            if trusted && !force {
                return Ok(());
            }
            let scan = index::scan_media(&cfg, &path, &stop)?;
            if trusted && scan.valid == len {
                return Ok(());
            }
            Some(scan)
        } else {
            None
        };
        ensure!(cfg.online(), "recording volume is offline");
        if self.with(|s| Ok(s.owns_path(&path) || index::segment_state(&s.db, rel)? != old))? {
            return Ok(());
        }
        let repaired = match scan {
            Some(scan) => scan.finish_media(&cfg, &deleted)?,
            None => None,
        };
        self.with(|s| {
            if s.owns_path(&path) || index::segment_state(&s.db, rel)? != old {
                return Ok(());
            }
            s.batch()?;
            index::apply_repair(&mut s.db, rel, repaired.as_ref(), true, &stop)?;
            s.dirty.insert(path.clone());
            s.total = s
                .total
                .saturating_sub(old.map_or(0, |(_, bytes, _)| bytes))
                .saturating_add(repaired.as_ref().map_or(0, |v| v.valid));
            Ok(())
        })
    }
}
