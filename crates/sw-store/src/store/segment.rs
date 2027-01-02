//! Single-stream media I/O. The coordinator is acquired only for shared state.
use super::*;

impl Access<'_> {
    fn create(&mut self, name: &str, frame: &Frame) -> Result<Segment> {
        const PRIOR_END: &str = "SELECT wall,seq FROM frames WHERE segment=(SELECT id FROM segments WHERE stream=? AND end_us IS NOT NULL ORDER BY wall DESC,id DESC LIMIT 1) ORDER BY wall DESC,off DESC LIMIT 1";
        let (prior, last_seq, cfg, ticket, reset, deleted) = self.with(|core| {
            let (prior, seq) = core
                .db
                .query_row(PRIOR_END, [name], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))
                })
                .optional()?
                .unwrap_or((0, None));
            let ticket = core.next_ticket;
            core.next_ticket -= 1;
            Ok((
                prior,
                seq,
                core.config.clone(),
                ticket,
                core.pending_gaps.contains(name),
                core.deleted.clone(),
            ))
        })?;
        let root = cfg.root.clone();
        let wall = frame.wall.max(prior);
        let day = OffsetDateTime::from_unix_timestamp(wall / 1_000_000)?.date();
        let dir = PathBuf::from(name).join(day.to_string());
        let base = last_seq
            .and_then(|s| u64::try_from(s).ok())
            .map_or(frame.sequence, |s| s.saturating_add(1).max(frame.sequence));
        let epoch = if reset && prior != 0 { "~r" } else { "" };
        let stem = format!("{}_{}~s{}{epoch}", wall, frame.pts, base);
        let class = if frame.incident { "~i" } else { "" };
        let mut rel = dir.join(format!("{stem}{class}.mp4"));
        let mut suffix = 0;
        while root.join(&rel).try_exists()? {
            suffix += 1;
            rel = dir.join(format!("{stem}~{suffix}{class}.mp4"));
        }
        let path = root.join(&rel);

        let mut opened = None;
        self.with(|core| {
            core.creating.insert(path.clone());
            Ok(())
        })?;
        let created = self.write_media(frame.init.len() as u64, ticket, || {
            opened = Some(cfg.create_segment(&rel, &frame.init, &deleted)?);
            Ok(())
        });
        self.with(|core| {
            core.creating.remove(&path);
            core.reservations.remove(&ticket);
            created?;
            core.batch()?;
            core.dirty.insert(path.clone());
            let format_id = index::intern_format(&core.db, &frame.init)?;
            core.db
                .prepare_cached(
                    "INSERT INTO segments(stream,path,wall,rtp,bytes,incident,format_id) VALUES(?,?,?,?,?,?,?)",
                )?
                .execute(params![
                    name,
                    rel.to_str(),
                    wall,
                    frame.pts,
                    frame.init.len() as i64,
                    frame.incident,format_id
                ])?;
            core.total += frame.init.len() as u64;
            core.stats.bytes += frame.init.len() as u64;
            core.active
                .insert(core.db.last_insert_rowid(), path.clone());
            Ok(Segment {
                format_id,
                generation: core.gate.generation(),
                gate: core.gate.clone(),
                deleted: core.deleted.clone(),
                file: opened.ok_or(Error::State("missing segment handle"))?,
                id: core.db.last_insert_rowid(),
                path,
                rel,
                covered: frame.wall,
                wall,
                wall_offset: wall - frame.wall,
                rtp: frame.pts,
                bytes: frame.init.len() as u64,
                init: frame.init.clone(),
                seq: 1,
                pending: vec![],
                pending_since: Instant::now(),
                pending_bytes: 0,
                payload_written: 0,
                sequence_bias: base - frame.sequence,
                stream: name.into(),
                last_tick: frame.pts,
                incident: frame.incident,
            })
        })
    }

    fn seal(&mut self, segment: &mut Segment) -> Result<()> {
        self.with(|core| core.seal(segment))
    }
    fn abandon(&mut self, segment: &Segment) -> Result<()> {
        self.with(|core| {
            core.discard_pending(segment);
            core.pending_gaps.insert(segment.stream.clone());
            if core.active.get(&segment.id) == Some(&segment.path) {
                core.active.remove(&segment.id);
                // Dirty rows are revisited regardless of their date.
                core.rescan_requested
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            Ok(())
        })
    }
    pub(super) fn close(&mut self, segment: &mut Segment) -> Result<()> {
        let result = self.flush(segment).and_then(|_| self.seal(segment));
        if result.is_err() {
            self.abandon(segment)?;
        }
        result
    }
    pub(super) fn event(&mut self, current: &mut Option<Segment>, event: Event) -> Result<()> {
        match event {
            Event::Discontinuity(name, lost) => {
                self.with(|core| {
                    core.stats.packet_loss += lost;
                    core.pending_gaps.insert(name);
                    Ok(())
                })?;
                if let Some(mut s) = current.take() {
                    self.close(&mut s)?;
                }
            }
            // The stream's queue does it ([`Lane::run`]): no segment has anything to do with it.
            Event::Maintenance => {
                if let Some(s) = current
                    && s.pending_since.elapsed() >= Duration::from_secs(2)
                    && let Err(error) = self.flush(s)
                {
                    self.abandon(s)?;
                    *current = None;
                    return Err(error);
                }
            }
            Event::Frame(name, mut frame) => {
                if let Some(s) = current.as_mut() {
                    let delta = frame.pts - s.last_tick;
                    ensure!(
                        (0..=i64::from(RATE) * 5).contains(&delta),
                        "non-monotone or discontinuous RTP timestamps"
                    );
                    if delta == 0 {
                        self.with(|core| {
                            core.stats.timestamp_ties += 1;
                            Ok(())
                        })?;
                    }
                    if let Some((_, dur)) = s.pending.last_mut() {
                        *dur = delta as u32
                    }
                    let change = !Arc::ptr_eq(&s.init, &frame.init) && s.init != frame.init;
                    // A change of class (the stream's recording mode changed) starts a new segment at the key,
                    // with no gap, as the segment length does.
                    let rotate = frame.key
                        && (frame.incident != s.incident
                            || self.with(|core| {
                                Ok(core.low_space
                                    || frame.pts - s.rtp
                                        >= i64::from(RATE) * core.config.segment_seconds)
                            })?);
                    // The second picture fixes the first IDR duration. Publish that first decodable fragment immediately.
                    let flush_due = (s.seq == 1 && !s.pending.is_empty())
                        || s.pending.len() >= 256
                        || s.pending_bytes.saturating_add(frame.data.len()) > 32 * 1024 * 1024
                        || s.pending_since.elapsed() >= Duration::from_secs(2)
                        || change
                        || rotate
                        || s.pending
                            .first()
                            .is_some_and(|(f, _)| frame.pts - f.pts >= i64::from(RATE));
                    let failed = if flush_due && let Err(error) = self.flush(s) {
                        self.abandon(s)?;
                        if !frame.key {
                            *current = None;
                            return Err(error);
                        }
                        self.with(|core| {
                            core.stats.storage_errors += 1;
                            Ok(())
                        })?;
                        eprintln!("closing failed fragment: {error}");
                        true
                    } else {
                        false
                    };
                    if !failed
                        && (change || rotate)
                        && let Err(error) = self.seal(s)
                    {
                        self.abandon(s)?;
                        *current = None;
                        return Err(error);
                    }
                    if failed || change || rotate {
                        *current = None
                    }
                }
                if current.is_none() {
                    if !frame.key {
                        return Ok(());
                    }
                    let seg = match self.create(&name, &frame) {
                        Ok(seg) => seg,
                        Err(e) => {
                            self.with(|core| {
                                core.pending_gaps.insert(name.clone());
                                Ok(())
                            })?;
                            return Err(e);
                        }
                    };
                    self.with(|core| {
                        let recovered = core.pending_gaps.remove(&name);
                        core.stats.gaps += u64::from(recovered);

                        Ok(())
                    })?;
                    *current = Some(seg);
                }
                let s = current.as_mut().ok_or(Error::State("missing segment"))?;
                let lasts = i64::from(frame.nominal) * 1_000_000 / i64::from(RATE);
                s.covered = s.covered.max(frame.wall + lasts);
                frame.wall += s.wall_offset;
                frame.sequence = frame
                    .sequence
                    .checked_add(s.sequence_bias)
                    .ok_or(Error::State("recording sequence overflow"))?;
                s.last_tick = frame.pts;
                let duration = frame.nominal;
                if s.pending.is_empty() {
                    s.pending_since = Instant::now();
                }
                s.pending_bytes += frame.data.len();
                self.with(|core| {
                    let tail = core.tail(s);
                    if let Some(prior) = tail.pending.last_mut() {
                        prior.sample.duration =
                            (frame.pts - s.pending.last().map_or(frame.pts, |(f, _)| f.pts)) as u32;
                    }
                    tail.pending.push(Picture {
                        camera_tick: frame.pts,
                        sequence: frame.sequence,
                        byte_end: s.payload_written + s.pending_bytes as u64,
                        wall: frame.wall,
                        sample: Sample {
                            key: frame.key,
                            size: frame.data.len().try_into()?,
                            duration,
                        },
                        payload: Payload::Buffered {
                            bytes: frame.data.clone(),
                            init: frame.init.clone(),
                        },
                    });
                    Ok(())
                })?;
                s.pending.push((frame, duration));
            }
        }
        Ok(())
    }
    fn flush(&mut self, s: &mut Segment) -> Result<()> {
        if s.pending.is_empty() {
            return Ok(());
        }
        let samples = s
            .pending
            .iter()
            .map(|(f, d)| {
                Ok(Sample {
                    size: f.data.len().try_into()?,
                    duration: *d,
                    key: f.key,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let start = (s.pending[0].0.pts - s.rtp) as u64;
        let mut header = ((12 + 8 * s.pending.len()) as u32).to_be_bytes().to_vec();
        header.extend_from_slice(b"freeswwc");
        for (frame, _) in &s.pending {
            header.extend_from_slice(&frame.wall.to_be_bytes());
        }
        header.extend(crate::mp4::fragment(s.seq, start, &samples)?);
        let payload: u64 = samples.iter().map(|x| u64::from(x.size)).sum();
        let n = header.len() as u64 + payload;
        self.book(n, s.id, Some(&s.path))?;
        let result = (|| -> Result<()> {
            let append = || -> io::Result<()> {
                #[cfg(any(test, feature = "test-fixtures"))]
                crate::volume::stall(&s.path);
                crate::volume::refuse_if_deleted(&s.deleted)?;
                let _appending = s
                    .gate
                    .appends
                    .read()
                    .map_err(|_| io::Error::other("storage gate poisoned"))?;
                if s.gate.generation() != s.generation {
                    return Err(io::Error::other("segment reconciled"));
                }
                let mut file = &s.file;
                let meta = file.metadata()?;
                #[cfg(unix)]
                if std::os::unix::fs::MetadataExt::nlink(&meta) == 0 {
                    return Err(io::ErrorKind::NotFound.into());
                }
                let actual = meta.len();
                if actual < s.bytes {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                if actual > s.bytes {
                    crate::volume::refuse_if_deleted(&s.deleted)?;
                    file.set_len(s.bytes)?;
                }
                #[cfg(test)]
                crate::tests::append_fault(
                    &s.path,
                    s.seq,
                    &mut file,
                    &header,
                    &s.pending[0].0.data,
                )?;
                let result = (|| -> io::Result<()> {
                    let mut bufs = Vec::with_capacity(1 + s.pending.len());
                    bufs.push(IoSlice::new(&header));
                    bufs.extend(s.pending.iter().map(|(f, _)| IoSlice::new(&f.data)));
                    let mut slice = &mut bufs[..];
                    while !slice.is_empty() {
                        // Checked before every write, not once per append: a call held on the drive (its metadata
                        // read above, or an earlier write) may outlive the location's deletion.
                        crate::volume::refuse_if_deleted(&s.deleted)?;
                        match file.write_vectored(slice) {
                            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                            Ok(n) => IoSlice::advance_slices(&mut slice, n),
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(())
                })();
                if result.is_err() && crate::volume::refuse_if_deleted(&s.deleted).is_ok() {
                    let _ = file.set_len(s.bytes);
                }
                result
            };
            if let Err(error) = append() {
                if s.gate.generation() != s.generation {
                    return Err(error.into());
                }
                self.retry(n, s.id, &error)?;
                append()?;
                self.with(|core| {
                    core.stats.successful_write_retries += 1;
                    Ok(())
                })?;
            }
            let mut off = s.bytes + header.len() as u64;
            let mut rows = Vec::with_capacity(samples.len());
            let mut byte_end = s.payload_written;
            for ((frame, _), sample) in s.pending.iter().zip(samples) {
                byte_end += u64::from(sample.size);
                rows.push(Row {
                    sequence: frame.sequence,
                    byte_end,
                    off,
                    wall: Some(frame.wall),
                    tick: (frame.pts - s.rtp) as u64,
                    sample,
                });
                off += u64::from(sample.size);
            }
            let mut index_failed = false;
            let indexed = self.with(|core| {
                ensure!(
                    core.active.get(&s.id) == Some(&s.path),
                    "segment already reconciled"
                );
                core.dirty.insert(s.path.clone());
                let indexed = (|| -> Result<()> {
                    core.batch()?;
                    let tx = core.db.savepoint()?;
                    index::insert(&tx, s.id, s.wall, s.rtp, &rows, off)?;
                    tx.commit()?;
                    Ok(())
                })();
                if let Err(error) = indexed {
                    index_failed = true;
                    return Err(error);
                }
                let tail = core.tail(s);
                tail.pending.clear();
                tail.written
                    .extend(rows.iter().zip(&s.pending).map(|(r, (frame, _))| Picture {
                        wall: frame.wall,
                        camera_tick: frame.pts,
                        sequence: frame.sequence,
                        byte_end: r.byte_end,
                        sample: r.sample,
                        payload: Payload::Disk(r.off),
                    }));
                core.stats.frames += rows.len() as u64;
                core.stats.bytes += n;
                core.saved_rate.add(core.started.elapsed().as_secs(), n);
                core.stats.payload_bytes += payload;
                core.total += n;
                core.reservations.remove(&s.id);
                Ok(())
            });
            if index_failed {
                crate::volume::refuse_if_deleted(&s.deleted)?;
                s.file.set_len(s.bytes)?;
            }
            indexed
        })();
        if let Err(e) = result {
            self.with(|core| {
                if core.active.get(&s.id) == Some(&s.path) {
                    core.reservations.remove(&s.id);
                }
                Ok(())
            })?;
            return Err(e);
        }
        s.bytes += n;
        s.payload_written += payload;
        s.seq += 1;
        s.pending.clear();
        s.pending_bytes = 0;
        Ok(())
    }
}
