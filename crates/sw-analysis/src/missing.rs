//! Why a camera's pictures are missing since its last analysed one: what the camera thread and the replay both ask, so
//! they follow one rule.

/// What happened since the last analysed picture. The decoder refusing a unit, and the wait for a key after it, lose
/// pictures that the source did send. Anything else (a break in the source's own stream: a reconnection, packets lost
/// before the decoder, a gap in the recording; or a stall already called) counts for the whole gap, whatever the
/// decoder did before or after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Missing {
    /// Nothing known: if pictures are missing, the source did not send them.
    #[default]
    Nothing,
    /// The decoder refused a unit.
    Refused,
    /// The source's stream broke, or the gap is otherwise more than a loss to the decoder.
    SourceBroke,
}

impl Missing {
    /// The decoder refused a unit.
    pub(crate) fn unit_refused(&mut self) {
        if *self == Missing::Nothing {
            *self = Missing::Refused;
        }
    }

    /// Something other than the decoder's refusals is in this gap.
    pub(crate) fn source_broke(&mut self) {
        *self = Missing::SourceBroke;
    }

    /// Whether the missing pictures were lost to the decoder: tell the step
    /// ([`crate::camera::CameraStep::pictures_lost`]), and do not stall it within [`crate::camera::LOST_GAP_US`].
    pub(crate) fn lost(self) -> bool {
        self == Missing::Refused
    }
}

#[cfg(test)]
mod tests {
    use super::Missing;

    #[test]
    fn only_a_refused_unit_with_an_unbroken_source_is_a_loss() {
        let mut missing = Missing::default();
        assert!(!missing.lost());
        missing.unit_refused();
        missing.unit_refused();
        assert!(missing.lost());
        missing.source_broke();
        assert!(!missing.lost(), "the source broke after it");
        missing.unit_refused();
        assert!(!missing.lost(), "the source broke before it");
    }
}
