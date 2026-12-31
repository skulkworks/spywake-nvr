//! Construct negotiated wire records directly from MP4-formatted recorder inputs.
use axum::body::Bytes;
use sw_api::Lane;
use sw_control::{Error, Result};
use sw_media::{AccessUnit, Parameters};
use sw_wire::{LaneOptions, Payload, Picture, Record, Sound, Track};

pub(super) fn permitted(lane: &Lane, p: &Parameters) -> bool {
    lane.codecs.iter().any(|c| {
        matches!(
            (c, p.codec),
            (sw_api::Codec::Avc, sw_media::Codec::H264)
                | (sw_api::Codec::Hevc, sw_media::Codec::H265)
        )
    })
}
fn config(p: &Parameters) -> Result<Bytes> {
    let expected = match p.codec {
        sw_media::Codec::H264 => b"avcC",
        sw_media::Codec::H265 => b"hvcC",
    };
    let data = &p.sample_entry;
    let mut at = 86;
    while let Some(header) = data.get(at..at + 8) {
        let len =
            u32::from_be_bytes(header[..4].try_into().map_err(|_| Error::Unavailable)?) as usize;
        if len < 8 || len > data.len() - at {
            break;
        }
        if &header[4..8] == expected {
            return Ok(data.slice(at + 8..at + len));
        }
        at += len;
    }
    Err(Error::Rule("unsupported_feature"))
}

/// The Timing record that opens an epoch: the detector period and p95 analysis delay, both zero when the lane gets
/// no tracks.
pub(super) fn timing(lane: u16, epoch: u32, period_us: u32, delay_us: u32) -> Result<Bytes> {
    Record {
        lane,
        epoch,
        payload: Payload::Timing {
            detector_period_us: period_us,
            analysis_delay_us: delay_us,
        },
    }
    .encode()
    .map_err(|_| Error::Unavailable)
}
/// One Tracks record: 1 to `MAX_TRACKS` entries at one sample time, on a lane that negotiated tracks.
pub(super) fn tracks(
    lane: &Lane,
    epoch: u32,
    sample_us: i64,
    entries: Vec<Track>,
) -> Result<Bytes> {
    Record {
        lane: lane.lane,
        epoch,
        payload: Payload::Tracks { sample_us, entries },
    }
    .encode_for(LaneOptions {
        tracks: lane.tracks,
        still: lane.still,
        ..Default::default()
    })
    .map_err(|_| Error::Unavailable)
}
/// One record of sound, on a lane that asked for it.
pub(super) fn sound(lane: &Lane, epoch: u32, sound: Sound) -> Result<Bytes> {
    Record {
        lane: lane.lane,
        epoch,
        payload: Payload::Sound(sound),
    }
    .encode_for(LaneOptions {
        sound: lane.sound,
        ..Default::default()
    })
    .map_err(|_| Error::Unavailable)
}
pub(super) fn encode(
    lane: &Lane,
    epoch: u32,
    unit: AccessUnit,
    reset: bool,
    still: bool,
    live_edge: bool,
) -> Result<Bytes> {
    let p = &unit.parameters;
    if !permitted(lane, p) {
        return Err(Error::Rule("unsupported_feature"));
    }
    let codec = match p.codec {
        sw_media::Codec::H264 => sw_wire::Codec::Avc,
        sw_media::Codec::H265 => sw_wire::Codec::Hevc,
    };
    let config = if reset { config(p)? } else { Bytes::new() };
    let payload = Picture {
        pts_us: unit.wall_us,
        dts_us: unit.wall_us,
        arrival_us: unit.arrival_us,
        capture_us: None,
        age_us: sw_control::now_us()?.saturating_sub(unit.wall_us).max(0) as u64,
        key: unit.key,
        reset,
        still,
        live_edge,
        codec,
        width: p.width,
        height: p.height,
        config,
        sequence: unit.sequence,
        data: unit.data,
    };
    Record {
        lane: lane.lane,
        epoch,
        payload: Payload::Picture(payload),
    }
    .encode_for(LaneOptions {
        avc: lane.codecs.iter().any(|c| matches!(c, sw_api::Codec::Avc)),
        hevc: lane.codecs.iter().any(|c| matches!(c, sw_api::Codec::Hevc)),
        ..Default::default()
    })
    .map_err(|_| Error::Rule("unsupported_feature"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    #[test]
    fn a_picture_carries_its_arrival_time_apart_from_its_presentation_time() {
        let lane: Lane = serde_json::from_value(serde_json::json!({
            "lane": 1, "camera_id": "aaaaaaaa-0000-4000-8000-00000000000a", "stream": "main",
            "source": {"kind": "live"}, "tracks": false, "codecs": ["avc"]
        }))
        .unwrap();
        let unit = AccessUnit {
            data: Bytes::from_static(&[0, 0, 0, 2, 0x65, 1]),
            parameters: Arc::new(Parameters {
                codec: sw_media::Codec::H264,
                sample_entry: Bytes::new(),
                width: 640,
                height: 360,
            }),
            key: true,
            wall_us: 1_000_000,
            arrival_us: 1_000_640,
            camera_tick: 90_000,
            sequence: 7,
            nominal_ticks: 4500,
        };
        let options = LaneOptions {
            avc: true,
            ..Default::default()
        };
        let wire = encode(&lane, 1, unit, false, false, true).unwrap();
        let Payload::Picture(p) = Record::decode_for(wire, options).unwrap().payload else {
            panic!("not a picture");
        };
        assert_eq!(
            (p.pts_us, p.dts_us, p.arrival_us),
            (1_000_000, 1_000_000, 1_000_640)
        );
    }
}
