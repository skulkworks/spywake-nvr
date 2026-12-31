//! A camera's own sound settings: how loud its microphone and its speaker are, and how much noise it takes out. The
//! camera holds them; they are read and written one at a time, and a camera answers only for those it has.
use crate::{
    Error, Result,
    device::Camera,
    vendor::{Table, boolean, parse, slot},
};

const CONFIG: &str = "/cgi-bin/configManager.cgi";

/// One sound setting of a camera, from 0 to 100.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// How loud the microphone is.
    Microphone,
    /// How much noise the camera takes out of its microphone's sound; 0 is off.
    NoiseReduction,
    /// How loud the speaker is.
    Speaker,
}

impl Level {
    /// Every setting, in the order a page shows them.
    pub const ALL: [Self; 3] = [Self::Microphone, Self::NoiseReduction, Self::Speaker];

    fn config(self) -> &'static str {
        match self {
            Self::Microphone => "AudioInputVolume",
            Self::NoiseReduction => "AudioInDenoise",
            Self::Speaker => "AudioOutputVolume",
        }
    }

    /// The value in the camera's answer, or `None` when the answer has none that can be shown.
    fn value(self, table: &Table, channel: u32) -> Option<u8> {
        let key = format!("{}[{channel}]", self.config());
        let number = |key: &str| table.get(key)?.trim().parse().ok().filter(|v| *v <= 100);
        match self {
            Self::NoiseReduction => {
                let level = number(&format!("{key}.level"))?;
                let off = boolean(table.get(&format!("{key}.enable"))) == Some(false);
                Some(if off { 0 } else { level })
            }
            _ => number(&key),
        }
    }

    /// What to write for `wanted`, given what the camera has. Noise reduction has a switch beside its level: 0 turns
    /// it off and keeps the level, and the switch is written only when it has to move.
    fn pairs(self, table: &Table, channel: u32, wanted: u8) -> Vec<(String, String)> {
        let key = format!("{}[{channel}]", self.config());
        if self != Self::NoiseReduction {
            return vec![(key, wanted.to_string())];
        }
        let switch = format!("{key}.enable");
        let on = boolean(table.get(&switch));
        let mut pairs = Vec::new();
        if on.is_some_and(|on| on != (wanted > 0)) {
            pairs.push((switch, (wanted > 0).to_string()));
        }
        if wanted > 0 || on.is_none() {
            pairs.push((format!("{key}.level"), wanted.to_string()));
        }
        pairs
    }
}

impl Camera {
    /// The hardware channel whose sound goes with `endpoint`. `Unsupported` for a camera without the vendor interface.
    pub async fn sound_channel(&self, endpoint: &url::Url) -> Result<u32> {
        if !self.has_vendor() {
            return Err(Error::Unsupported);
        }
        let profiles = self.profiles().await?;
        let profile = profiles
            .iter()
            .find(|p| p.serves(endpoint))
            .ok_or(Error::Stale)?;
        Ok(slot(profile)?.0)
    }

    async fn sound_table(&self, level: Level) -> Result<Table> {
        let params = [("action", "getConfig"), ("name", level.config())];
        let text = self
            .onvif
            .http
            .get_optional(level.config(), CONFIG, &params)
            .await?;
        Ok(parse(&text))
    }

    /// `level` as the camera has it now, or `None` when the camera has no such setting.
    pub async fn sound_level(&self, channel: u32, level: Level) -> Result<Option<u8>> {
        match self.sound_table(level).await {
            Ok(table) => Ok(level.value(&table, channel)),
            Err(Error::Unsupported) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Set `level` and read back what the camera has then, which may not be what was asked for. `Unsupported` when the
    /// camera has no such setting (nothing is sent then) or refuses the change.
    pub async fn set_sound_level(&self, channel: u32, level: Level, wanted: u8) -> Result<u8> {
        if wanted > 100 {
            return Err(Error::Invalid);
        }
        let before = self.sound_table(level).await?;
        level.value(&before, channel).ok_or(Error::Unsupported)?;
        let pairs = level.pairs(&before, channel, wanted);
        let params: Vec<_> = std::iter::once(("action", "setConfig"))
            .chain(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .collect();
        if params.len() > 1 {
            let http = &self.onvif.http;
            let answer = http.get_optional("SetSoundLevel", CONFIG, &params).await?;
            if answer.trim() != "OK" {
                return Err(Error::Unsupported);
            }
        }
        self.sound_level(channel, level)
            .await?
            .ok_or(Error::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_reduction_at_0_is_off_and_moving_up_turns_it_on() {
        let level = Level::NoiseReduction;
        let table = |on: bool| {
            parse(&format!(
                "table.AudioInDenoise[0].enable={on}\r\ntable.AudioInDenoise[0].level=50"
            ))
        };
        let pair = |leaf: &str, value: &str| (format!("AudioInDenoise[0].{leaf}"), value.into());
        assert_eq!(level.value(&table(true), 0), Some(50));
        assert_eq!(level.value(&table(false), 0), Some(0));
        assert_eq!(level.pairs(&table(true), 0, 15), [pair("level", "15")]);
        assert_eq!(level.pairs(&table(true), 0, 0), [pair("enable", "false")]);
        assert_eq!(
            level.pairs(&table(false), 0, 15),
            [pair("enable", "true"), pair("level", "15")]
        );
        assert!(level.pairs(&table(false), 0, 0).is_empty());
    }
}
