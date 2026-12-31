//! A place's turns in a process of their own.
//!
//! A read or write on a network drive that stopped answering can't be interrupted, and a process can't end while one of its
//! threads is in one: the server would stop, but couldn't be started again. So everything that touches a place's disk runs
//! in a helper process, which can be left behind. The server's side is [`turn`], the helper's is [`serve`], and between them
//! is one stream of messages. The events are read by the server, which has the archive open, and sent over piece by piece;
//! the helper answers every piece, so neither side gets ahead of the other.
use crate::{
    Copy, Fault, Place, Prepared, Ready, Source, Turn,
    folder::{Chosen, Files},
    place::Rules,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io::{self, Read, Write},
    path::PathBuf,
    time::Duration,
};

/// A piece of a file is at most this long: anything longer isn't from the other side.
pub(crate) const LONGEST: usize = 64 << 20;

/// What a turn is told.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Order {
    /// What the owner set.
    pub rules: Rules,
    /// The folders whose disks copies must not be on.
    pub kept: Vec<PathBuf>,
    /// The time.
    pub now_us: i64,
    /// A clock that only goes forward.
    pub up: Duration,
}

/// What a turn did, and the disk's free bytes at its last look.
#[derive(Debug)]
pub struct Done {
    /// See [`Place::turn`].
    pub result: Result<Turn, Fault>,
    /// See [`Place::free`].
    pub free: Option<u64>,
}

/// From the server.
#[derive(Serialize, Deserialize)]
enum Tell {
    Turn(Order),
    Ready {
        bytes: u64,
        day: String,
        name: String,
    },
    Gone,
    /// The event couldn't be read, or everything is to stop.
    Broken(Wire),
    Start(String),
    /// That many bytes follow.
    Piece(usize),
    End,
    Written,
}

/// From the helper.
#[derive(Serialize, Deserialize)]
enum Say {
    /// It is still at work.
    Step,
    Prepare(Copy),
    /// Send the event's files.
    Write,
    Took,
    /// The disk refused a piece: don't send the rest.
    Refused,
    Done {
        result: Result<Turn, Wire>,
        free: Option<u64>,
    },
}

/// A fault on its way to the other process.
#[derive(Serialize, Deserialize)]
pub(crate) struct Wire(String, String);

impl From<&Fault> for Wire {
    fn from(fault: &Fault) -> Wire {
        let (kind, text) = match fault {
            Fault::Disk(e) => ("disk", e.to_string()),
            Fault::Home(why) => ("home", why.clone()),
            Fault::Queue(why) => ("queue", why.clone()),
            Fault::Refused(why) => ("refused", why.clone()),
            Fault::Stopped => ("stopped", String::new()),
            other => (other.code().unwrap_or("disk"), String::new()),
        };
        Wire(kind.into(), text)
    }
}

impl From<Wire> for Fault {
    fn from(Wire(kind, text): Wire) -> Fault {
        match kind.as_str() {
            "not_connected" => Fault::NotConnected,
            "folder_gone" => Fault::FolderGone,
            "not_allowed" => Fault::NotAllowed,
            "not_writable" => Fault::NotWritable,
            "full" => Fault::Full,
            "same_drive" => Fault::SameDrive,
            "not_answering" => Fault::NotAnswering,
            "auth" => Fault::Auth,
            "not_found" => Fault::NoBucket,
            "connect" => Fault::Connect,
            "timeout" => Fault::Timeout,
            "tls" => Fault::Tls,
            "clock" => Fault::Clock,
            "busy" => Fault::Busy,
            "refused" => Fault::Refused(text),
            "home" => Fault::Home(text),
            "queue" => Fault::Queue(text),
            "stopped" => Fault::Stopped,
            _ => Fault::Disk(io::Error::other(text)),
        }
    }
}

/// Sends a message.
pub fn send(stream: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let text = serde_json::to_vec(message)?;
    let length = u32::try_from(text.len()).map_err(io::Error::other)?;
    stream.write_all(&length.to_le_bytes())?;
    stream.write_all(&text)
}

/// Waits for a message.
pub fn receive<T: DeserializeOwned>(stream: &mut impl Read) -> io::Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let text = bytes(stream, u32::from_le_bytes(length) as usize)?;
    Ok(serde_json::from_slice(&text)?)
}

fn bytes(stream: &mut impl Read, length: usize) -> io::Result<Vec<u8>> {
    if length > LONGEST {
        return Err(io::Error::other("a message is too long"));
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn unexpected() -> io::Error {
    io::Error::other("an unexpected message")
}

/// The server's side: has the helper at the other end of `stream` do a turn, and gives it what `source` reads. `step` is
/// called at every sign of life. An error is the helper's end, not the disk's.
pub fn turn(
    stream: &mut (impl Read + Write),
    order: Order,
    source: &mut dyn Source,
    step: &dyn Fn(),
) -> io::Result<Done> {
    send(stream, &Tell::Turn(order))?;
    loop {
        let say = receive(stream)?;
        step();
        match say {
            Say::Step => {}
            Say::Prepare(copy) => match source.prepare(&copy) {
                Ok(Ready::Copy(Prepared {
                    bytes,
                    day,
                    name,
                    write,
                })) => {
                    send(stream, &Tell::Ready { bytes, day, name })?;
                    // It may clear older copies first, or decide against this one.
                    let done = loop {
                        let say = receive(stream)?;
                        step();
                        match say {
                            Say::Step => {}
                            Say::Write => break None,
                            Say::Done { result, free } => break Some((result, free)),
                            _ => return Err(unexpected()),
                        }
                    };
                    if let Some((result, free)) = done {
                        return Ok(over(result, free));
                    }
                    let mut away = Away {
                        stream,
                        step,
                        refused: false,
                        broken: None,
                    };
                    let written = write(&mut away);
                    let (refused, broken) = (away.refused, away.broken);
                    if let Some(e) = broken {
                        return Err(e);
                    }
                    match written {
                        // It says itself what was the matter.
                        _ if refused => {}
                        Ok(()) => send(stream, &Tell::Written)?,
                        Err(fault) => send(stream, &Tell::Broken((&fault).into()))?,
                    }
                }
                Ok(Ready::Gone) => send(stream, &Tell::Gone)?,
                Err(fault) => send(stream, &Tell::Broken((&fault).into()))?,
            },
            Say::Done { result, free } => return Ok(over(result, free)),
            _ => return Err(unexpected()),
        }
    }
}

fn over(result: Result<Turn, Wire>, free: Option<u64>) -> Done {
    Done {
        result: result.map_err(Fault::from),
        free,
    }
}

/// The files of a copy, written by the helper.
struct Away<'a, S> {
    stream: &'a mut S,
    step: &'a dyn Fn(),
    refused: bool,
    /// The helper ended.
    broken: Option<io::Error>,
}

impl<S: Read + Write> Away<'_, S> {
    fn tell(&mut self, tell: &Tell, bytes: &[u8]) -> Result<(), Fault> {
        let answer = send(self.stream, tell)
            .and_then(|()| self.stream.write_all(bytes))
            .and_then(|()| receive(self.stream));
        (self.step)();
        match answer {
            Ok(Say::Took) => Ok(()),
            Ok(Say::Refused) => {
                self.refused = true;
                Err(Fault::Stopped)
            }
            Ok(_) => {
                self.broken = Some(unexpected());
                Err(Fault::Stopped)
            }
            Err(e) => {
                self.broken = Some(e);
                Err(Fault::Stopped)
            }
        }
    }
}

impl<S: Read + Write> Files for Away<'_, S> {
    fn start(&mut self, name: &str) -> Result<(), Fault> {
        self.tell(&Tell::Start(name.into()), &[])
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), Fault> {
        for piece in bytes.chunks(LONGEST) {
            self.tell(&Tell::Piece(piece.len()), piece)?;
        }
        Ok(())
    }
    fn end(&mut self) -> Result<(), Fault> {
        self.tell(&Tell::End, &[])
    }
}

/// The helper's side: does the turns it is told to until the server closes `stream` or ends. `apart` says whether a folder is
/// on another disk than those it is given.
pub fn serve(
    stream: &mut (impl Read + Write),
    place: &mut Place,
    apart: &dyn Fn(&Chosen, &[PathBuf]) -> bool,
) -> io::Result<()> {
    loop {
        let order = match receive(stream) {
            Ok(Tell::Turn(order)) => order,
            Ok(_) => return Err(unexpected()),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut home = Home {
            stream,
            left: false,
        };
        let result = place.turn(&order.rules, &mut home, order.now_us, order.up, &|chosen| {
            apart(chosen, &order.kept)
        });
        if home.left {
            return Ok(());
        }
        let result = result.map_err(|fault| Wire::from(&fault));
        let free = place.free();
        send(stream, &Say::Done { result, free })?;
    }
}

/// The server, asked for events.
struct Home<'a, S> {
    stream: &'a mut S,
    /// It ended.
    left: bool,
}

impl<S: Read + Write> Home<'_, S> {
    fn ask(&mut self, say: &Say) -> Result<Tell, Fault> {
        let answer = send(self.stream, say).and_then(|()| receive(self.stream));
        answer.map_err(|_| {
            self.left = true;
            Fault::Stopped
        })
    }

    fn write(&mut self, files: &mut dyn Files) -> Result<(), Fault> {
        let mut tell = self.ask(&Say::Write)?;
        loop {
            let taken = match tell {
                Tell::Start(name) => files.start(&name),
                Tell::Piece(length) => match bytes(self.stream, length) {
                    Ok(piece) => files.write(&piece),
                    Err(_) => {
                        self.left = true;
                        return Err(Fault::Stopped);
                    }
                },
                Tell::End => files.end(),
                Tell::Written => return Ok(()),
                Tell::Broken(fault) => return Err(fault.into()),
                _ => Err(Fault::Disk(unexpected())),
            };
            if let Err(fault) = taken {
                self.left |= send(self.stream, &Say::Refused).is_err();
                return Err(fault);
            }
            tell = self.ask(&Say::Took)?;
        }
    }
}

impl<S: Read + Write> Source for Home<'_, S> {
    fn prepare(&mut self, copy: &Copy) -> Result<Ready<'_>, Fault> {
        match self.ask(&Say::Prepare(copy.clone()))? {
            Tell::Ready { bytes, day, name } => Ok(Ready::Copy(Prepared {
                bytes,
                day,
                name,
                write: Box::new(move |files| self.write(files)),
            })),
            Tell::Gone => Ok(Ready::Gone),
            Tell::Broken(fault) => Err(fault.into()),
            _ => Err(Fault::Disk(unexpected())),
        }
    }

    fn stopped(&mut self) -> bool {
        self.left |= send(self.stream, &Say::Step).is_err();
        self.left
    }
}
