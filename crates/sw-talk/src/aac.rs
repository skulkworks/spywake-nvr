//! AAC-LC at 16 kHz by AudioToolbox, as Dahua-type cameras take it: blocks of 1024 samples, nothing before or after them.
use crate::{Failed, RATE};
use std::{ffi::c_void, ptr};

const BLOCK: usize = 1_024;
/// Bits a second. What a real camera played in a test.
const BITRATE: u32 = 48_000;

/// `AudioStreamBasicDescription`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Description {
    sample_rate: f64,
    format: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}
/// `AudioBuffer`.
#[repr(C)]
struct Buffer {
    channels: u32,
    size: u32,
    data: *mut c_void,
}
/// `AudioBufferList` with the one buffer that one channel has. A struct in a struct, as Apple has it: the pointer in the
/// inner one leaves a gap after `count`.
#[repr(C)]
struct Buffers {
    count: u32,
    buffer: Buffer,
}
impl Buffers {
    fn of(data: *mut c_void, size: usize) -> Self {
        Self {
            count: 1,
            buffer: Buffer {
                channels: 1,
                size: size as u32,
                data,
            },
        }
    }
}
/// `AudioStreamPacketDescription`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PacketDescription {
    start: i64,
    frames: u32,
    size: u32,
}
type Converter = *mut c_void;
type Input = unsafe extern "C" fn(
    Converter,
    *mut u32,
    *mut Buffers,
    *mut *mut PacketDescription,
    *mut c_void,
) -> i32;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioConverterNew(
        from: *const Description,
        to: *const Description,
        out: *mut Converter,
    ) -> i32;
    fn AudioConverterDispose(converter: Converter) -> i32;
    fn AudioConverterSetProperty(
        converter: Converter,
        id: u32,
        size: u32,
        data: *const c_void,
    ) -> i32;
    fn AudioConverterFillComplexBuffer(
        converter: Converter,
        input: Input,
        user: *mut c_void,
        packets: *mut u32,
        out: *mut Buffers,
        descriptions: *mut PacketDescription,
    ) -> i32;
}

const fn code(name: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*name)
}
/// Says "nothing more for now": the converter hands this back and goes on with the next call.
const LATER: i32 = code(b"swlt") as i32;

fn pcm() -> Description {
    Description {
        sample_rate: RATE.into(),
        format: code(b"lpcm"),
        // Whole numbers with a sign, packed.
        flags: 4 | 8,
        bytes_per_packet: 2,
        frames_per_packet: 1,
        bytes_per_frame: 2,
        channels_per_frame: 1,
        bits_per_channel: 16,
        reserved: 0,
    }
}
fn aac() -> Description {
    Description {
        sample_rate: RATE.into(),
        format: code(b"aac "),
        frames_per_packet: BLOCK as u32,
        channels_per_frame: 1,
        ..Default::default()
    }
}

/// A block of samples for one call of the converter.
struct Feed {
    samples: [i16; BLOCK],
    given: bool,
}
unsafe extern "C" fn feed(
    _: Converter,
    packets: *mut u32,
    out: *mut Buffers,
    _: *mut *mut PacketDescription,
    user: *mut c_void,
) -> i32 {
    // SAFETY: the converter calls this inside `block`, which passes its own `Feed` and waits; `packets` and `out` are the
    // converter's, valid for the call. The samples stay where they are until that call has returned.
    let (feed, packets, out) = unsafe { (&mut *user.cast::<Feed>(), &mut *packets, &mut *out) };
    if feed.given {
        *packets = 0;
        return LATER;
    }
    feed.given = true;
    *packets = BLOCK as u32;
    *out = Buffers::of(feed.samples.as_mut_ptr().cast(), BLOCK * 2);
    0
}

pub(crate) struct Aac {
    converter: Converter,
    waiting: Vec<i16>,
}
// SAFETY: a converter isn't bound to a thread, and only one call at a time reaches it, through `&mut self`.
unsafe impl Send for Aac {}

impl Aac {
    pub fn new() -> Result<Self, Failed> {
        let mut converter = ptr::null_mut();
        // SAFETY: both descriptions are whole and outlive the call, which writes the converter it made.
        let made = unsafe { AudioConverterNew(&pcm(), &aac(), &mut converter) };
        if made != 0 || converter.is_null() {
            return Err(Failed);
        }
        let encoder = Self {
            converter,
            waiting: Vec::with_capacity(2 * BLOCK),
        };
        // SAFETY: the property is a u32, given with its size.
        let set = unsafe {
            AudioConverterSetProperty(converter, code(b"brat"), 4, ptr::from_ref(&BITRATE).cast())
        };
        if set != 0 {
            return Err(Failed);
        }
        Ok(encoder)
    }

    pub fn push(&mut self, samples: &[i16]) -> Result<Vec<Vec<u8>>, Failed> {
        self.waiting.extend_from_slice(samples);
        let mut out = vec![];
        while self.waiting.len() >= BLOCK {
            let mut feed = Feed {
                samples: [0; BLOCK],
                given: false,
            };
            feed.samples.copy_from_slice(&self.waiting[..BLOCK]);
            self.waiting.drain(..BLOCK);
            out.extend(self.block(&mut feed)?);
        }
        Ok(out)
    }

    /// One block in, and one out, but for the first ones: the encoder looks ahead.
    fn block(&mut self, input: &mut Feed) -> Result<Option<Vec<u8>>, Failed> {
        // Larger than any block there can be: 6144 bits for one channel.
        let mut data = vec![0u8; 1_536];
        let mut out = Buffers::of(data.as_mut_ptr().cast(), data.len());
        let (mut packets, mut description) = (1, PacketDescription::default());
        // SAFETY: `feed` matches the call's type and gets `input`, which lives through it; `out` says how much room `data`
        // has, and there is room for the one packet asked for and its description.
        let status = unsafe {
            AudioConverterFillComplexBuffer(
                self.converter,
                feed,
                ptr::from_mut(input).cast(),
                &mut packets,
                &mut out,
                &mut description,
            )
        };
        if status != 0 && status != LATER {
            return Err(Failed);
        }
        if packets == 0 {
            return Ok(None);
        }
        let (start, size) = (description.start.max(0) as usize, description.size as usize);
        let whole = data.get(start..start + size).filter(|b| !b.is_empty());
        whole.map(|b| Some(b.to_vec())).ok_or(Failed)
    }
}
impl Drop for Aac {
    fn drop(&mut self) {
        // SAFETY: made by `AudioConverterNew` and given back once.
        unsafe { AudioConverterDispose(self.converter) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    struct Block {
        data: Vec<u8>,
        description: PacketDescription,
        given: bool,
    }
    unsafe extern "C" fn feed_back(
        _: Converter,
        packets: *mut u32,
        out: *mut Buffers,
        descriptions: *mut *mut PacketDescription,
        user: *mut c_void,
    ) -> i32 {
        // SAFETY: as in `feed`.
        unsafe {
            let block = &mut *user.cast::<Block>();
            if block.given {
                *packets = 0;
                return LATER;
            }
            block.given = true;
            *packets = 1;
            *out = Buffers::of(block.data.as_mut_ptr().cast(), block.data.len());
            if !descriptions.is_null() {
                *descriptions = &mut block.description;
            }
        }
        0
    }
    fn decode(blocks: &[Vec<u8>]) -> Vec<i16> {
        let mut converter = ptr::null_mut();
        // SAFETY: as in `Aac::new`.
        assert_eq!(
            unsafe { AudioConverterNew(&aac(), &pcm(), &mut converter) },
            0
        );
        let mut samples = vec![];
        for data in blocks {
            let mut block = Block {
                description: PacketDescription {
                    size: data.len() as u32,
                    ..Default::default()
                },
                data: data.clone(),
                given: false,
            };
            let mut part = vec![0i16; BLOCK];
            let mut out = Buffers::of(part.as_mut_ptr().cast(), BLOCK * 2);
            let mut frames = BLOCK as u32;
            // SAFETY: as in `Aac::block`.
            let status = unsafe {
                AudioConverterFillComplexBuffer(
                    converter,
                    feed_back,
                    ptr::from_mut(&mut block).cast(),
                    &mut frames,
                    &mut out,
                    ptr::null_mut(),
                )
            };
            assert!(status == 0 || status == LATER, "{status}");
            samples.extend(&part[..frames as usize]);
        }
        // SAFETY: as in `drop`.
        unsafe { AudioConverterDispose(converter) };
        samples
    }

    #[test]
    fn a_sound_comes_back_out_of_its_blocks_and_little_of_it_waits() {
        let mut encoder = Aac::new().unwrap();
        // Two seconds of 700 Hz that begin after a second of silence.
        let wave: Vec<i16> = (0..48_000)
            .map(|n| match n {
                0..16_000 => 0,
                n => ((2. * PI * 700. * n as f32 / 16_000.).sin() * 12_000.) as i16,
            })
            .collect();
        let mut blocks = vec![];
        for part in wave.chunks(320) {
            blocks.extend(encoder.push(part).unwrap());
        }
        // 46 whole blocks went in; at most two wait inside.
        assert!((44..=46).contains(&blocks.len()), "{}", blocks.len());
        assert!(blocks.iter().all(|b| b.len() < 700));
        let heard = decode(&blocks);
        let begins = heard.iter().position(|x| x.unsigned_abs() > 6_000).unwrap();
        let late = begins as i64 - 16_000;
        assert!((0..=3_200).contains(&late), "{late} samples late");
        let steady = &heard[begins + 2_048..begins + 18_048];
        let crossings = steady
            .windows(2)
            .filter(|p| (p[0] < 0) != (p[1] < 0))
            .count();
        assert!((1_398..=1_402).contains(&crossings), "{crossings}");
        let peak = steady.iter().map(|x| x.unsigned_abs()).max().unwrap();
        assert!((11_000..13_000).contains(&peak), "{peak}");
    }
}
