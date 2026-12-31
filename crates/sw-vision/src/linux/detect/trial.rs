//! Whether the graphics card may be used, found out in a process of its own.
//!
//! A graphics driver can take the whole program down (Mesa's software Vulkan did, with the Float16 model), hang, compute
//! wrongly or be slower than the processor. So the program first starts itself once more with a hidden argument, and that
//! process ([`run_trial`]) looks at a drawn picture on the card and on the processor. Only a card that finds the same
//! things in reasonable time is used: with the Float16 model, or else, in a second trial, with the Float32 one.
//!
//! The answer is kept in memory, by model, and nowhere else. A new driver or card comes with a new start of the server,
//! which tries again; so does a detector that failed while running ([`forget`]).

use super::runtime::{self, look};
use super::{Precision, vulkan};
use crate::outputs::{Family, Letterbox};
use crate::{RawDetection, load_package};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// How long a trial may take. A look takes milliseconds, and preparing the model for a card well under a second on the
/// ones measured; other drivers may need longer the first time, and a small processor seconds for each of its own looks.
const LIMIT: Duration = Duration::from_secs(60);
/// A card may need this many times what the processor needs for a look: it leaves the processor free.
const SLOWER: u32 = 2;
/// How far the card's results may lie from the processor's: in confidence, and in each edge as a share of the picture. The
/// cards measured are within 0.01 on this picture.
const CONFIDENCE_OFF: f32 = 0.15;
const EDGE_OFF: f32 = 0.03;
/// Detections weaker than this may be missing on either side.
const COUNTS: f32 = 0.3;
/// What the answer's line starts with, in case a driver writes to the same output.
const MARK: &str = "detector-trial ";

/// What a trial found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    /// The card works, by this name.
    Works(String),
    /// There is no card, or no use in trying it with the other model, for this reason.
    NoCard(String),
    /// The card did not do it, for this reason.
    Fails(String),
}

/// Where a model is to run: on the card of this name and in this precision, or on the processor for this reason.
pub(super) type Verdict = Result<(String, Precision), String>;

static KEPT: Mutex<BTreeMap<String, Verdict>> = Mutex::new(BTreeMap::new());

/// Where the model `package` (its hash) in `dir` is to run, trying the card with the process `start` makes unless that was
/// done before. A second caller waits for the first one's trial.
pub(super) fn verdict(
    package: &str,
    dir: &Path,
    start: &dyn Fn(&Path, Precision) -> Command,
) -> Verdict {
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(verdict) = kept.get(package) {
        return verdict.clone();
    }
    let verdict = judge(|precision| ask(start(dir, precision), LIMIT));
    kept.insert(package.to_string(), verdict.clone());
    verdict
}

/// Has the card tried again when the model `package` is next loaded.
pub(super) fn forget(package: &str) {
    KEPT.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(package);
}

/// Keeps the model `package` off the card, for `reason`, until it is forgotten.
pub(super) fn refuse(package: &str, reason: &str) {
    KEPT.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(package.to_string(), Err(reason.to_string()));
}

/// Float16 first, then Float32 if there is a card at all.
fn judge(mut ask: impl FnMut(Precision) -> Answer) -> Verdict {
    let mut why = String::new();
    for precision in [Precision::Half, Precision::Full] {
        match ask(precision) {
            Answer::Works(card) => return Ok((card, precision)),
            Answer::NoCard(reason) => return Err(reason),
            Answer::Fails(reason) => {
                eprintln!(
                    "sw-vision: the {} model does not run on the graphics card: {reason}",
                    precision.name()
                );
                why = reason;
            }
        }
    }
    Err(why)
}

/// Runs a trial and reads its answer. Whatever goes wrong with it is the card's failure.
fn ask(mut command: Command, limit: Duration) -> Answer {
    let started = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match started {
        Ok(child) => child,
        Err(e) => {
            return Answer::Fails(format!(
                "the graphics card's trial could not be started ({e})"
            ));
        }
    };
    // Read as it comes: a driver that says much would otherwise fill the pipe and stand still.
    let (answers, answer) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(out).split(b'\n').map_while(Result::ok) {
                let json = line.strip_prefix(MARK.as_bytes());
                if let Some(said) = json.and_then(|json| serde_json::from_slice(json).ok()) {
                    let _ = answers.send(said);
                }
            }
        });
    }
    let until = Instant::now() + limit;
    let status: ExitStatus = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                // Not waited for here: one stuck inside the driver doesn't end until the kernel lets it go, if ever.
                std::thread::spawn(move || child.wait());
                return Answer::NoCard(format!(
                    "the graphics card did not answer within {} s in a trial",
                    limit.as_secs()
                ));
            }
        }
    };
    match answer.recv_timeout(Duration::from_secs(1)) {
        Ok(answer) if status.success() => answer,
        _ => {
            eprintln!("sw-vision: the graphics card's trial ended with {status}");
            Answer::Fails("the graphics card's driver failed in a trial".to_string())
        }
    }
}

/// The trial itself, in the process started for it: looks at the drawn picture with the model in `dir`, on the card in
/// `precision` and on the processor, and prints what it found.
pub fn run_trial(dir: &Path, precision: Precision) {
    let answer = tried(dir, precision).unwrap_or_else(Answer::Fails);
    if let Ok(json) = serde_json::to_string(&answer) {
        println!("{MARK}{json}");
    }
}

fn tried(dir: &Path, precision: Precision) -> Result<Answer, String> {
    let (manifest, _) = load_package(dir).map_err(|e| e.to_string())?;
    let family = Family::parse(&manifest.family).ok_or("the model's family is not known")?;
    let whole = Letterbox::new(manifest.input, 1.0).ok_or("the model has no input")?;
    let runtime = runtime::get().map_err(|e| e.to_string())?;
    let card = match runtime.cards().and_then(|()| vulkan::card()) {
        Ok(card) => card,
        Err(reason) => return Ok(Answer::NoCard(reason)),
    };
    let picture = drawing(manifest.input as usize);
    let timed = |precision, looks: usize| -> Result<(Vec<RawDetection>, Duration), String> {
        let mut session = runtime.session(dir, precision)?;
        // The first looks on a card prepare it.
        look(&mut session, family, &picture, &whole)?;
        let mut found = vec![];
        let mut fastest = Duration::MAX;
        for _ in 0..looks {
            let start = Instant::now();
            found = look(&mut session, family, &picture, &whole)?;
            fastest = fastest.min(start.elapsed());
        }
        Ok((found, fastest))
    };
    let (on_card, card_time) = timed(Some(precision), 5)?;
    let (on_processor, processor_time) = timed(None, 1)?;
    if !agree(&on_card, &on_processor) {
        return Err("the graphics card gave wrong results in a trial".to_string());
    }
    if card_time > processor_time * SLOWER {
        return Err(format!(
            "the graphics card needs {} ms for a look, and the processor {} ms",
            card_time.as_millis(),
            processor_time.as_millis()
        ));
    }
    Ok(Answer::Works(card))
}

/// Whether two looks at one picture found the same: every detection that counts, on either side, has its like on the
/// other, and the strongest are alike even when none counts.
fn agree(a: &[RawDetection], b: &[RawDetection]) -> bool {
    let near = |x: f32, y: f32, off: f32| (x - y).abs() <= off;
    let alike = |x: &RawDetection, y: &RawDetection| {
        let (p, q) = (x.rect, y.rect);
        x.label == y.label
            && near(x.confidence, y.confidence, CONFIDENCE_OFF)
            && near(p.x, q.x, EDGE_OFF)
            && near(p.y, q.y, EDGE_OFF)
            && near(p.x + p.w, q.x + q.w, EDGE_OFF)
            && near(p.y + p.h, q.y + q.h, EDGE_OFF)
    };
    let found_in = |these: &[RawDetection], those: &[RawDetection]| {
        these
            .iter()
            .filter(|d| d.confidence >= COUNTS)
            .all(|d| those.iter().any(|other| alike(d, other)))
    };
    let top = |all: &[RawDetection]| all.first().map_or(0.0, |d| d.confidence);
    found_in(a, b) && found_in(b, a) && near(top(a), top(b), CONFIDENCE_OFF)
}

/// A drawn picture with two things the models know well, a stop sign and a clock (confidence 0.96 and 0.86 with RF-DETR
/// Medium), as `side`×`side` planes of 0 to 255 RGB.
fn drawing(side: usize) -> Vec<f32> {
    const WHITE: [f32; 3] = [245.0, 245.0, 245.0];
    const DARK: [f32; 3] = [30.0, 30.0, 30.0];
    /// The strokes of STOP: left, top, right, bottom.
    const LETTERS: [[f32; 4]; 14] = [
        [0.137, 0.235, 0.182, 0.247],
        [0.137, 0.274, 0.182, 0.286],
        [0.137, 0.313, 0.182, 0.325],
        [0.137, 0.235, 0.149, 0.280],
        [0.170, 0.280, 0.182, 0.325],
        [0.192, 0.235, 0.242, 0.247],
        [0.211, 0.235, 0.223, 0.325],
        [0.252, 0.235, 0.302, 0.247],
        [0.252, 0.313, 0.302, 0.325],
        [0.252, 0.235, 0.264, 0.325],
        [0.290, 0.235, 0.302, 0.325],
        [0.313, 0.235, 0.325, 0.325],
        [0.313, 0.235, 0.363, 0.247],
        [0.313, 0.274, 0.363, 0.286],
    ];
    let colour = |x: f32, y: f32| -> [f32; 3] {
        let within = |[l, t, r, b]: [f32; 4]| x > l && x < r && y > t && y < b;
        // The sign: an octagon on a post.
        let (across, down) = ((x - 0.25).abs(), (y - 0.28).abs());
        let sign = across.max(down).max((across + down) / 2f32.sqrt());
        if sign < 0.138 {
            let white = LETTERS.iter().any(|&stroke| within(stroke));
            return if white { WHITE } else { [190.0, 25.0, 35.0] };
        }
        if sign < 0.15 {
            return WHITE;
        }
        // The clock: twelve dots and two hands, at three o'clock.
        let (across, down) = (x - 0.72, y - 0.25);
        let from_middle = across.hypot(down);
        if from_middle < 0.135 {
            let hour = (across.atan2(-down) / std::f32::consts::FRAC_PI_6).round()
                * std::f32::consts::FRAC_PI_6;
            let dot = (across - 0.115 * hour.sin()).hypot(down + 0.115 * hour.cos()) < 0.008;
            let hands = within([0.714, 0.15, 0.726, 0.255]) || within([0.715, 0.243, 0.79, 0.257]);
            return if dot || hands { DARK } else { WHITE };
        }
        if from_middle < 0.15 {
            return DARK;
        }
        if within([0.238, 0.3, 0.262, 0.85]) {
            return [120.0, 120.0, 120.0];
        }
        if y < 0.62 {
            [150.0, 185.0, 225.0]
        } else {
            [90.0, 130.0, 70.0]
        }
    };
    let mut planes = vec![0f32; 3 * side * side];
    for row in 0..side {
        for column in 0..side {
            let centre = |i: usize| (i as f32 + 0.5) / side as f32;
            for (c, value) in colour(centre(column), centre(row)).into_iter().enumerate() {
                planes[(c * side + row) * side + column] = value;
            }
        }
    }
    planes
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_geom::Rect;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    /// A trial that crashes, hangs, says nothing or fails after its answer is the card's failure; only a whole answer from a
    /// process that ended well counts.
    #[test]
    fn a_trial_that_crashes_or_hangs_speaks_against_the_card() {
        let limit = Duration::from_millis(500);
        let works = r#"echo noise; echo 'detector-trial {"works":"Card"}'"#;
        assert_eq!(ask(shell(works), limit), Answer::Works("Card".into()));
        // More than a pipe holds, and a process left behind that keeps it open.
        let much = format!("head -c 300000 /dev/zero | tr '\\0' '\\n'; sleep 20 & {works}");
        let whole = Duration::from_secs(5);
        assert_eq!(ask(shell(&much), whole), Answer::Works("Card".into()));
        assert!(matches!(ask(shell("sleep 20"), limit), Answer::NoCard(_)));
        for bad in [
            "kill -KILL $$",
            "true",
            r#"echo 'detector-trial {"works":"Card"}'; exit 3"#,
        ] {
            let started = Instant::now();
            let answer = ask(shell(bad), limit);
            assert!(matches!(answer, Answer::Fails(_)), "{bad}: {answer:?}");
            assert!(started.elapsed() < Duration::from_secs(5), "{bad}");
        }
    }

    #[test]
    fn float32_is_tried_after_float16_and_not_without_a_card() {
        let fails = || Answer::Fails("slow".into());
        let mut asked = vec![];
        let verdict = judge(|p| {
            asked.push(p);
            match p {
                Precision::Half => fails(),
                Precision::Full => Answer::Works("Card".into()),
            }
        });
        assert_eq!(verdict, Ok(("Card".into(), Precision::Full)));
        assert_eq!(asked, [Precision::Half, Precision::Full]);
        assert_eq!(judge(|_| fails()), Err("slow".into()));
        let mut asked = 0;
        let none = judge(|_| {
            asked += 1;
            Answer::NoCard("none".into())
        });
        assert_eq!((none, asked), (Err("none".into()), 1));
    }

    #[test]
    fn results_agree_only_when_both_sides_found_the_same() {
        let at = |label, confidence, x| RawDetection {
            rect: Rect::from_corners(x, 0.2, x + 0.3, 0.6).unwrap(),
            confidence,
            label,
        };
        let right = [at(13, 0.96, 0.1), at(85, 0.86, 0.6)];
        assert!(agree(&right, &[at(13, 0.95, 0.11), at(85, 0.88, 0.6)]));
        assert!(agree(&right, &[right[0], right[1], at(1, 0.2, 0.5)]));
        for wrong in [
            vec![],
            vec![right[0]],
            vec![right[0], at(84, 0.86, 0.6)],
            vec![right[0], at(85, 0.6, 0.6)],
            vec![right[0], at(85, 0.86, 0.5)],
            vec![right[0], right[1], at(1, 0.5, 0.5)],
        ] {
            assert!(
                !agree(&right, &wrong) && !agree(&wrong, &right),
                "{wrong:?}"
            );
        }
        assert!(agree(&[], &[]));
    }
}
