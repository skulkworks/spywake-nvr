//! CPU and memory of a case process's own helper processes: the XPC services launchd starts for it, such as
//! VideoToolbox's decoder service. As the early prototype did, they are found in the process's launchd pid domain
//! (`launchctl print pid/<pid>`) and kept only when the executable is the XPC bundle that the service's label names;
//! an instance is a pid with its start time, so a reused pid is never charged.
//!
//! The prototype read them with `ps`, but `ps` is setuid root and `sandbox-exec` (the network guard every bench run is
//! under) refuses to start setuid programs, so this reads them with libproc instead: `proc_pidpath` for the executable,
//! `proc_pid_rusage` for CPU time, resident size and start time. That needs the helper to run as the same user, which
//! a client's XPC services do. Shared system daemons (`aned` for the Neural Engine, Metal's and the Neural Engine's
//! compiler services) are not in the pid domain and are not counted, as in the prototype.

use crate::report::Helper;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

/// Accumulates helper CPU and peak memory across polls.
#[derive(Default)]
pub struct Sampler {
    by_instance: BTreeMap<Instance, Counters>,
    /// Executable path to the bundle identifier of the XPC bundle holding it (cached).
    bundles: BTreeMap<String, Option<String>>,
}

#[derive(Clone, Debug, Ord, PartialOrd, Eq, PartialEq)]
struct Instance {
    pid: u32,
    started: u64,
    command: String,
    service: String,
}

#[derive(Default)]
struct Counters {
    first: Option<f64>,
    last: f64,
    peak_mib: f64,
}

/// One helper process read at one moment.
#[derive(Clone, Debug, PartialEq)]
struct Reading {
    pid: u32,
    /// Start time, in the kernel's absolute time units (only compared for equality).
    started: u64,
    /// Executable path.
    command: String,
    /// User and system CPU seconds so far.
    cpu_s: f64,
    /// Resident size, MiB.
    resident_mib: f64,
}

impl Sampler {
    /// Samples the helpers of `pid` now. `baseline` marks the start of the measured window: CPU an instance had
    /// used before it is not counted; an instance first seen later is charged all its CPU.
    pub fn poll(&mut self, pid: u32, baseline: bool) {
        let Some(labels) = launchctl_services(pid) else {
            return;
        };
        let readings: Vec<Reading> = labels.keys().filter_map(|&p| read_process(p)).collect();
        self.record(&labels, &readings, baseline, &mut bundle_id);
    }

    /// Records one set of readings, given the service labels by pid. `bundle_of` names the XPC bundle an executable
    /// belongs to.
    fn record(
        &mut self,
        labels: &BTreeMap<u32, String>,
        readings: &[Reading],
        baseline: bool,
        bundle_of: &mut dyn FnMut(&str) -> Option<String>,
    ) {
        for r in readings {
            let Some(service) = labels.get(&r.pid) else {
                continue;
            };
            let bundle = self
                .bundles
                .entry(r.command.clone())
                .or_insert_with(|| bundle_of(&r.command));
            if bundle.as_ref() != Some(service) {
                continue;
            }
            let instance = Instance {
                pid: r.pid,
                started: r.started,
                command: r.command.clone(),
                service: service.clone(),
            };
            let c = self.by_instance.entry(instance).or_default();
            if c.first.is_none() {
                c.first = Some(if baseline { r.cpu_s } else { 0.0 });
            }
            c.last = r.cpu_s;
            c.peak_mib = c.peak_mib.max(r.resident_mib);
        }
    }

    /// Helpers seen since the first poll, by service, with CPU as a percentage of one core over `seconds`.
    pub fn report(&self, seconds: f64) -> Vec<Helper> {
        let mut by_service: BTreeMap<String, Helper> = BTreeMap::new();
        for (instance, c) in &self.by_instance {
            let h = by_service
                .entry(instance.service.clone())
                .or_insert_with(|| Helper {
                    service: instance.service.clone(),
                    command: Path::new(&instance.command)
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    ..Helper::default()
                });
            h.instances += 1;
            if seconds > 0.0 {
                h.cpu_pct += 100.0 * (c.last - c.first.unwrap_or(0.0)).max(0.0) / seconds;
            }
            h.peak_mib += c.peak_mib;
        }
        by_service.into_values().collect()
    }
}

/// The services in `pid`'s launchd domain, by their pid (0 for one not running is left out).
fn launchctl_services(pid: u32) -> Option<BTreeMap<u32, String>> {
    let out = Command::new("/bin/launchctl")
        .args(["print", &format!("pid/{pid}")])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| service_pids(&String::from_utf8_lossy(&out.stdout)))
}

/// Parses the `services = { ... }` block of `launchctl print`: lines of `pid status label`.
fn service_pids(output: &str) -> BTreeMap<u32, String> {
    let mut found = BTreeMap::new();
    let mut inside = false;
    for line in output.lines().map(str::trim) {
        if !inside {
            inside = line == "services = {";
            continue;
        }
        if line == "}" {
            break;
        }
        let mut fields = line.split_whitespace();
        if let (Some(pid), Some(_), Some(label)) = (fields.next(), fields.next(), fields.next())
            && let Ok(id) = pid.parse::<u32>()
            && id != 0
        {
            found.insert(id, label.to_string());
        }
    }
    found
}

/// Reads a process with libproc; `None` if it has gone or cannot be read.
fn read_process(pid: u32) -> Option<Reading> {
    let id = i32::try_from(pid).ok()?;
    let mut path = vec![0u8; 4 * 1024];
    // SAFETY: `proc_pidpath` writes at most `buffersize` bytes into the buffer we own and returns the length.
    let len = unsafe { libc::proc_pidpath(id, path.as_mut_ptr().cast(), path.len() as u32) };
    if len <= 0 {
        return None;
    }
    path.truncate(len as usize);
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: with flavour `RUSAGE_INFO_V4` the kernel fills a `rusage_info_v4`, which is what the buffer holds.
    let rc = unsafe { libc::proc_pid_rusage(id, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `proc_pid_rusage` returned 0, so the struct is filled (and it was zeroed before).
    let info = unsafe { info.assume_init() };
    let ticks = info.ri_user_time.saturating_add(info.ri_system_time);
    Some(Reading {
        pid,
        started: info.ri_proc_start_abstime,
        command: String::from_utf8_lossy(&path).into_owned(),
        cpu_s: ticks as f64 * nanoseconds_per_tick() / 1e9,
        resident_mib: info.ri_resident_size as f64 / f64::from(1u32 << 20),
    })
}

/// `proc_pid_rusage` gives CPU time in Mach absolute time units; this converts them to nanoseconds.
fn nanoseconds_per_tick() -> f64 {
    // Declared here: the `libc` binding is deprecated in favour of a crate that is not in the lock file.
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
    }
    let mut base = Timebase { numer: 0, denom: 0 };
    // SAFETY: `mach_timebase_info` fills the struct we own, which matches the C layout.
    let rc = unsafe { mach_timebase_info(&mut base) };
    if rc != 0 || base.denom == 0 {
        return 1.0;
    }
    f64::from(base.numer) / f64::from(base.denom)
}

/// The bundle identifier of the `.xpc` bundle holding `command`, read from its `Info.plist` with `plutil`.
fn bundle_id(command: &str) -> Option<String> {
    let bundle = Path::new(command)
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "xpc"))?;
    let out = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleIdentifier", "raw", "-o", "-"])
        .arg(bundle.join("Contents/Info.plist"))
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DECODER: &str = "/System/Library/Frameworks/VideoToolbox.framework/Versions/A/XPCServices/VTDecoderXPCService.xpc/Contents/MacOS/VTDecoderXPCService";

    fn bundle_of(command: &str) -> Option<String> {
        (command == DECODER).then(|| "com.apple.coremedia.videodecoder".to_string())
    }

    fn reading(pid: u32, started: u64, command: &str, cpu_s: f64, resident_mib: f64) -> Reading {
        Reading {
            pid,
            started,
            command: command.into(),
            cpu_s,
            resident_mib,
        }
    }

    #[test]
    fn parses_launchctl_services() {
        let text = "pid/1 = {\n\tsecurity context = {\n\t\tuid = 501\n\t}\n\tservices = {\n\t\t  4242      - \tcom.apple.coremedia.videodecoder\n\t\t     0      -  com.apple.idle\n\t}\n\tservice stubs = {\n\t\tcom.apple.OSLogService\n\t}\n}\n";
        let found = service_pids(text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[&4242], "com.apple.coremedia.videodecoder");
    }

    #[test]
    fn charges_window_cpu_and_never_a_reused_pid() {
        let labels = BTreeMap::from([(42, "com.apple.coremedia.videodecoder".to_string())]);
        let mut s = Sampler::default();
        let mut b = bundle_of;
        s.record(&labels, &[reading(42, 7, DECODER, 1.0, 2.0)], true, &mut b);
        s.record(&labels, &[reading(42, 7, DECODER, 3.0, 4.0)], false, &mut b);
        // The pid now runs something else, and later is not in the domain: neither is charged.
        s.record(
            &labels,
            &[reading(42, 9, "/bin/sleep", 50.0, 99.0)],
            false,
            &mut b,
        );
        s.record(
            &BTreeMap::new(),
            &[reading(42, 7, DECODER, 55.0, 99.0)],
            false,
            &mut b,
        );
        let report = s.report(4.0);
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].instances, 1);
        assert_eq!(report[0].cpu_pct, 50.0);
        assert_eq!(report[0].peak_mib, 4.0);
        assert_eq!(report[0].command, "VTDecoderXPCService");
    }

    #[test]
    fn an_instance_first_seen_in_the_window_is_charged_all_its_cpu() {
        let labels = BTreeMap::from([(7, "com.apple.coremedia.videodecoder".to_string())]);
        let mut s = Sampler::default();
        let mut b = bundle_of;
        s.record(&labels, &[reading(7, 1, DECODER, 2.0, 1.0)], false, &mut b);
        assert_eq!(s.report(2.0)[0].cpu_pct, 100.0);
        // A restarted helper on the same pid is a second instance.
        s.record(&labels, &[reading(7, 2, DECODER, 1.0, 1.0)], false, &mut b);
        assert_eq!(s.report(2.0)[0].instances, 2);
    }

    #[test]
    fn reads_this_process_with_libproc() {
        let r = read_process(std::process::id()).unwrap();
        assert!(r.cpu_s > 0.0 && r.resident_mib > 0.0 && r.started > 0);
        assert!(r.command.contains("analysis"), "{}", r.command);
    }
}
