//! The helper processes, which do everything on a place's disk (see [`sw_backup::helper`]): this same program, started with
//! [`ARGUMENT`]. One that a disk holds on to is told to end and left behind; the server's own end never waits for it.
use super::disks;
use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use sw_backup::{Place, Queue, helper};

/// The program's first argument for a helper.
const ARGUMENT: &str = "backup-helper";
/// The second for one that sends to online storage. Which, and with what key, it is told over its stream.
pub const ONLINE: &str = "online";
/// How often a wait for a helper looks whether it is still worth waiting.
const TICK: Duration = Duration::from_millis(250);

/// Helpers that were told to end and that a disk still holds on to, at most one for each place and one for the look at a
/// folder. While there is one no other is started: it would only be held as well.
#[derive(Default)]
pub struct Left(Mutex<BTreeMap<String, Child>>);

impl Left {
    /// Takes note of those that have ended since. They stay in the system's list of processes until somebody does.
    pub fn look(&self) {
        super::lock(&self.0).retain(|_, child| matches!(child.try_wait(), Ok(None)));
    }

    /// Whether one is left behind for `whom`.
    pub fn holds(&self, whom: &str) -> bool {
        self.look();
        super::lock(&self.0).contains_key(whom)
    }

    fn keep(&self, whom: &str, child: Child) {
        super::lock(&self.0).insert(whom.to_owned(), child);
    }
}

/// A helper, told to end when this is dropped.
pub struct Helper<G> {
    /// None once it has ended or was left behind.
    child: Option<Child>,
    left: Arc<Left>,
    whom: String,
    stream: UnixStream,
    /// Whether to go on waiting for it.
    pub go_on: G,
}

impl<G: Fn() -> bool> Helper<G> {
    /// Starts one: for the place whose queue, ID and server are given, for [`ONLINE`], or for a look at a folder. An error of the kind
    /// [`io::ErrorKind::TimedOut`] when the last one for `whom` is still held.
    pub fn start(left: &Arc<Left>, whom: &str, arguments: &[&str], go_on: G) -> Result<Self> {
        if left.holds(whom) {
            return Err(io::Error::from(io::ErrorKind::TimedOut).into());
        }
        let (stream, theirs) = UnixStream::pair()?;
        stream.set_read_timeout(Some(TICK))?;
        stream.set_write_timeout(Some(TICK))?;
        let child = Command::new(std::env::current_exe()?)
            .arg(ARGUMENT)
            .args(arguments)
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            // Not in the server's group: whoever stops that waits for every process in it.
            .process_group(0)
            .spawn()
            .context("starting a backup helper")?;
        Ok(Helper {
            child: Some(child),
            left: left.clone(),
            whom: whom.to_owned(),
            stream,
            go_on,
        })
    }

    fn wait<T>(&mut self, mut step: impl FnMut(&mut UnixStream) -> io::Result<T>) -> io::Result<T> {
        loop {
            match step(&mut self.stream) {
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock) => {
                    if !(self.go_on)() {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                }
                other => return other,
            }
        }
    }
}

impl<G: Fn() -> bool> Read for Helper<G> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.wait(|s| s.read(buffer))
    }
}

impl<G: Fn() -> bool> Write for Helper<G> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.wait(|s| s.write(bytes))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<G> Drop for Helper<G> {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = child.kill();
        // Ended at once unless a disk holds on to it. Then nobody waits: it ends when the disk lets go.
        for _ in 0..20 {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.left.keep(&self.whom, child);
    }
}

/// Runs a helper when the program was started as one. Returns whether it was.
pub fn run_if_asked() -> Result<bool> {
    let mut arguments = std::env::args().skip(1);
    if arguments.next().as_deref() != Some(ARGUMENT) {
        return Ok(false);
    }
    super::worker::give_way();
    let mut server = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let arguments: Vec<String> = arguments.collect();
    match arguments.as_slice() {
        [] => {
            let look: disks::Look = helper::receive(&mut server)?;
            helper::send(&mut server, &disks::look_at(&look))?;
        }
        [online] if online == ONLINE => sw_backup::online::serve(server)?,
        [queue, id, installation] => {
            let mut place = Place::new(id, installation, Queue::open(queue.as_ref())?);
            helper::serve(&mut server, &mut place, &disks::apart)?;
        }
        _ => bail!("a backup helper is started by the server"),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_left_behind_counts_until_it_has_ended_and_was_waited_for() {
        let left = Left::default();
        let mut held = Command::new("cat");
        let mut child = held.stdin(Stdio::piped()).spawn().unwrap();
        let input = child.stdin.take();
        let pid = child.id().to_string();
        left.keep("attic", child);
        assert!(left.holds("attic") && !left.holds("cellar"));
        // The disk lets go.
        drop(input);
        let ended = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            !left.holds("attic")
        });
        assert!(ended);
        let listed = Command::new("ps").args(["-p", &pid]).output().unwrap();
        assert!(!listed.status.success(), "it is still in the list");
    }
}
