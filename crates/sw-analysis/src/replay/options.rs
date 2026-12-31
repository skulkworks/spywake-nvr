//! Replay options and finished per-camera detector counts recorded in `runs.options` (JSON, no extra dependencies).

use std::fmt::Write as _;

use sw_geom::Us;

/// Replay options and finished per-camera detector stats stored as JSON in `runs.options`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayOptionsRecord {
    /// Inclusive start of the replayed hours in microseconds.
    pub from_us: Us,
    /// Exclusive end of the replayed hours in microseconds.
    pub to_us: Us,
    /// Explicit `--source` override (`"main"` or `"sub"`), or `None` for each camera's own setting.
    pub source: Option<String>,
    /// Maximum native tiles per detector run (0 to 4).
    pub tiles: u8,
    /// Explicit `--schedule` override, or `None` for each camera's own schedule.
    pub schedule: Option<String>,
    /// Detector worker threads used.
    pub workers: usize,
    /// Final replay outcome (`"completed"`, `"interrupted"`, or `"failed"`), or `None` while still in progress.
    pub outcome: Option<String>,
    /// Number of writes lost before reaching the store (0 for a lossless replay).
    pub dropped_writes: u64,
    /// Per-camera options and finished counts (zero counts when first written at start, filled in at finish).
    pub cameras: Vec<CameraRunStats>,
    /// Cameras skipped before replay started (for example with no footage in the window).
    pub skipped: Vec<SkippedCamera>,
}

/// One camera skipped before replay started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkippedCamera {
    /// Camera identifier.
    pub camera_id: String,
    /// Camera display name.
    pub name: String,
    /// Stream that would have been replayed (`"main"` or `"sub"`).
    pub stream: String,
    /// Machine-readable reason (`"no_footage"`).
    pub reason: String,
}

/// One camera's replayed stream and detector counts stored inside [`ReplayOptionsRecord`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CameraRunStats {
    /// Camera identifier.
    pub id: String,
    /// Effective stream replayed (`"main"` or `"sub"`), if recorded.
    pub source: Option<String>,
    /// Analysis picture height in pixels (for example 360 for 16:9, 480 for 4:3).
    pub analysis_height: u16,
    /// Pictures analysed.
    pub pictures: u64,
    /// Detector tickets issued.
    pub tickets: u64,
    /// Detector runs completed.
    pub runs: u64,
    /// Full-picture detector calls completed.
    pub full_calls: u64,
    /// Native-resolution tile detector calls completed.
    pub tile_calls: u64,
    /// Detector `detect` calls that returned an error.
    pub failed_calls: u64,
    /// Detector tickets that failed before `detect` ran (model load, closed pool, or lost reply).
    pub ticket_errors: u64,
    /// Cumulative detector call time on full pictures, in microseconds.
    pub full_time_us: u64,
    /// Cumulative detector call time on native tiles, in microseconds.
    pub tile_time_us: u64,
    /// Microseconds of footage actually read in the window (recording gaps excluded).
    pub coverage_us: u64,
    /// Recording gaps encountered.
    pub gaps: u64,
    /// Decode errors encountered.
    pub decode_errors: u64,
}

impl ReplayOptionsRecord {
    /// Serialises the record to a JSON object string.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{");
        let _ = write!(
            out,
            "\"from_us\":{},\"to_us\":{},",
            self.from_us, self.to_us
        );
        out.push_str("\"source\":");
        push_opt_str(&mut out, self.source.as_deref());
        let _ = write!(out, ",\"tiles\":{},\"schedule\":", self.tiles);
        push_opt_str(&mut out, self.schedule.as_deref());
        let _ = write!(out, ",\"workers\":{},\"outcome\":", self.workers);
        push_opt_str(&mut out, self.outcome.as_deref());
        let _ = write!(
            out,
            ",\"dropped_writes\":{},\"cameras\":[",
            self.dropped_writes
        );
        for (i, c) in self.cameras.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            push_str(&mut out, &c.id);
            out.push_str(",\"source\":");
            push_opt_str(&mut out, c.source.as_deref());
            let _ = write!(
                out,
                ",\"analysis_height\":{},\"pictures\":{},\"tickets\":{},\"runs\":{},\"full_calls\":{},\"tile_calls\":{},\"failed_calls\":{},\"ticket_errors\":{},\"full_time_us\":{},\"tile_time_us\":{},\"coverage_us\":{},\"gaps\":{},\"decode_errors\":{}}}",
                c.analysis_height,
                c.pictures,
                c.tickets,
                c.runs,
                c.full_calls,
                c.tile_calls,
                c.failed_calls,
                c.ticket_errors,
                c.full_time_us,
                c.tile_time_us,
                c.coverage_us,
                c.gaps,
                c.decode_errors
            );
        }
        out.push_str("],\"skipped\":[");
        for (i, s) in self.skipped.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"camera_id\":");
            push_str(&mut out, &s.camera_id);
            out.push_str(",\"name\":");
            push_str(&mut out, &s.name);
            out.push_str(",\"stream\":");
            push_str(&mut out, &s.stream);
            out.push_str(",\"reason\":");
            push_str(&mut out, &s.reason);
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    /// Parses a JSON object written by [`to_json`](Self::to_json); returns `None` if malformed or missing `from_us`/`to_us`.
    pub fn from_json(text: &str) -> Option<ReplayOptionsRecord> {
        let mut p = Parser::new(text);
        let obj = p.parse_value()?.into_object()?;
        p.skip_ws();
        if !p.eof() {
            return None;
        }
        let from_us = obj.get_i64("from_us")?;
        let to_us = obj.get_i64("to_us")?;
        let source = obj.get_opt_str("source")?;
        let tiles = u8::try_from(obj.get_u64("tiles").unwrap_or(0)).ok()?;
        let schedule = obj.get_opt_str("schedule")?;
        let workers = usize::try_from(obj.get_u64("workers").unwrap_or(0)).ok()?;
        let outcome = obj.get_opt_str("outcome")?;
        let dropped_writes = obj.get_u64("dropped_writes").unwrap_or(0);
        let mut cameras = Vec::new();
        if let Some(arr) = obj.get_array("cameras") {
            for item in arr {
                let c = item.as_object()?;
                cameras.push(CameraRunStats {
                    id: c.get_str("id")?.to_owned(),
                    source: c.get_opt_str("source")?,
                    analysis_height: u16::try_from(c.get_u64("analysis_height").unwrap_or(360))
                        .ok()?,
                    pictures: c.get_u64("pictures").unwrap_or(0),
                    tickets: c.get_u64("tickets").unwrap_or(0),
                    runs: c.get_u64("runs").unwrap_or(0),
                    full_calls: c.get_u64("full_calls").unwrap_or(0),
                    tile_calls: c.get_u64("tile_calls").unwrap_or(0),
                    failed_calls: c.get_u64("failed_calls").unwrap_or(0),
                    ticket_errors: c.get_u64("ticket_errors").unwrap_or(0),
                    full_time_us: c.get_u64("full_time_us").unwrap_or(0),
                    tile_time_us: c.get_u64("tile_time_us").unwrap_or(0),
                    coverage_us: c.get_u64("coverage_us").unwrap_or(0),
                    gaps: c.get_u64("gaps").unwrap_or(0),
                    decode_errors: c.get_u64("decode_errors").unwrap_or(0),
                });
            }
        }
        let mut skipped = Vec::new();
        if let Some(arr) = obj.get_array("skipped") {
            for item in arr {
                let s = item.as_object()?;
                skipped.push(SkippedCamera {
                    camera_id: s.get_str("camera_id")?.to_owned(),
                    name: s.get_str("name")?.to_owned(),
                    stream: s.get_str("stream")?.to_owned(),
                    reason: s.get_str("reason")?.to_owned(),
                });
            }
        }
        Some(ReplayOptionsRecord {
            from_us,
            to_us,
            source,
            tiles,
            schedule,
            workers,
            outcome,
            dropped_writes,
            cameras,
            skipped,
        })
    }
}

fn push_opt_str(out: &mut String, value: Option<&str>) {
    match value {
        Some(s) => push_str(out, s),
        None => out.push_str("null"),
    }
}

fn push_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

// --- Minimal JSON parser for ReplayOptionsRecord ---

#[derive(Debug)]
enum JsonVal {
    Null,
    Bool,
    Int(i128),
    Float,
    Str(String),
    Array(Vec<JsonVal>),
    Object(JsonObj),
}

#[derive(Debug)]
struct JsonObj(Vec<(String, JsonVal)>);

impl JsonVal {
    fn into_object(self) -> Option<JsonObj> {
        match self {
            JsonVal::Object(o) => Some(o),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&JsonObj> {
        match self {
            JsonVal::Object(o) => Some(o),
            _ => None,
        }
    }
}

impl JsonObj {
    fn get(&self, key: &str) -> Option<&JsonVal> {
        self.0.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn get_i64(&self, key: &str) -> Option<i64> {
        match self.get(key)? {
            JsonVal::Int(n) => i64::try_from(*n).ok(),
            _ => None,
        }
    }

    fn get_u64(&self, key: &str) -> Option<u64> {
        match self.get(key)? {
            JsonVal::Int(n) => u64::try_from(*n).ok(),
            _ => None,
        }
    }

    fn get_str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn get_opt_str(&self, key: &str) -> Option<Option<String>> {
        match self.get(key) {
            None | Some(JsonVal::Null) => Some(None),
            Some(JsonVal::Str(s)) => Some(Some(s.clone())),
            _ => None,
        }
    }

    fn get_array(&self, key: &str) -> Option<&[JsonVal]> {
        match self.get(key)? {
            JsonVal::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_value(&mut self) -> Option<JsonVal> {
        self.skip_ws();
        match self.peek()? {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonVal::Str),
            b't' => self.eat_lit(b"true").then_some(JsonVal::Bool),
            b'f' => self.eat_lit(b"false").then_some(JsonVal::Bool),
            b'n' => self.eat_lit(b"null").then_some(JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => None,
        }
    }

    fn eat_lit(&mut self, lit: &[u8]) -> bool {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_object(&mut self) -> Option<JsonVal> {
        if !self.eat(b'{') {
            return None;
        }
        self.skip_ws();
        let mut entries = Vec::new();
        if self.eat(b'}') {
            return Some(JsonVal::Object(JsonObj(entries)));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if !self.eat(b':') {
                return None;
            }
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            if self.eat(b'}') {
                return Some(JsonVal::Object(JsonObj(entries)));
            }
            if !self.eat(b',') {
                return None;
            }
        }
    }

    fn parse_array(&mut self) -> Option<JsonVal> {
        if !self.eat(b'[') {
            return None;
        }
        self.skip_ws();
        let mut items = Vec::new();
        if self.eat(b']') {
            return Some(JsonVal::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            if self.eat(b']') {
                return Some(JsonVal::Array(items));
            }
            if !self.eat(b',') {
                return None;
            }
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if !self.eat(b'"') {
            return None;
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex =
                            std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?).ok()?;
                        self.pos += 4;
                        let code = u32::from_str_radix(hex, 16).ok()?;
                        out.push(char::from_u32(code)?);
                    }
                    _ => return None,
                }
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn parse_number(&mut self) -> Option<JsonVal> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return None;
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return None;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return None;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        if is_float {
            let _: f64 = slice.parse().ok()?;
            Some(JsonVal::Float)
        } else {
            slice.parse::<i128>().ok().map(JsonVal::Int)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_record_round_trips_through_json() {
        let record = ReplayOptionsRecord {
            from_us: 1_700_000_000_000_000,
            to_us: 1_700_007_200_000_000,
            source: Some("main".to_string()),
            tiles: 2,
            schedule: Some("steady-2".to_string()),
            workers: 2,
            outcome: Some("completed".to_string()),
            dropped_writes: 0,
            cameras: vec![CameraRunStats {
                id: "cam-\"1\"".to_string(),
                source: Some("main".to_string()),
                analysis_height: 360,
                pictures: 1200,
                tickets: 240,
                runs: 240,
                full_calls: 240,
                tile_calls: 310,
                failed_calls: 1,
                ticket_errors: 2,
                full_time_us: 4_800_000,
                tile_time_us: 6_200_000,
                coverage_us: 59_800_000,
                gaps: 1,
                decode_errors: 2,
            }],
            skipped: vec![SkippedCamera {
                camera_id: "cam-2".to_string(),
                name: "Back \"Porch\"".to_string(),
                stream: "main".to_string(),
                reason: "no_footage".to_string(),
            }],
        };
        let text = record.to_json();
        // Verify serde_json (a dev-dependency) parses it as valid JSON too.
        let _: serde_json::Value = serde_json::from_str(&text).expect("valid json");
        assert_eq!(ReplayOptionsRecord::from_json(&text), Some(record));
        assert_eq!(ReplayOptionsRecord::from_json("not json"), None);

        // Legacy options JSON written before `skipped` existed still parses with an empty list.
        let legacy = "{\"from_us\":100,\"to_us\":200,\"source\":null,\"tiles\":0,\"schedule\":null,\"workers\":2,\"outcome\":\"completed\",\"dropped_writes\":0,\"cameras\":[]}";
        let parsed = ReplayOptionsRecord::from_json(legacy).expect("legacy json");
        assert!(parsed.skipped.is_empty());
    }
}
