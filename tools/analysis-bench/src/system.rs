//! Facts about the machine, read with stock macOS commands and `sysctl`. Nothing here returns a host or user name
//! except [`private_names`], whose strings are only ever used to check that the results do not contain them.

use std::process::Command;

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .env("LC_ALL", "C")
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `uptime`'s line (time, how long up, sessions, load averages), or an empty string.
pub fn uptime() -> String {
    run("/usr/bin/uptime", &[]).unwrap_or_default()
}

/// A `sysctl` value as text, or an empty string.
pub fn sysctl(name: &str) -> String {
    run("/usr/sbin/sysctl", &["-n", name]).unwrap_or_default()
}

/// The machine model, chip, CPU count, memory and macOS version.
pub fn machine() -> crate::report::Machine {
    crate::report::Machine {
        model: sysctl("hw.model"),
        chip: sysctl("machdep.cpu.brand_string"),
        cpus: sysctl("hw.logicalcpu").parse().unwrap_or(0),
        memory_gib: sysctl("hw.memsize")
            .parse::<f64>()
            .map_or(0.0, |b| b / f64::from(1u32 << 30)),
        macos: run("/usr/bin/sw_vers", &["-productVersion"]).unwrap_or_default(),
        macos_build: run("/usr/bin/sw_vers", &["-buildVersion"]).unwrap_or_default(),
    }
}

/// Raises this process's nice level to `level` unless it is already that high. `ps` and `nice` cannot report the
/// level under `sandbox-exec` (one is setuid, the other has no query form), so the binary does it itself.
pub fn lower_priority(level: i32) {
    // SAFETY: plain calls on this process. `getpriority` can return -1 as a real value, so errno is cleared first.
    unsafe {
        *libc::__error() = 0;
        let now = libc::getpriority(libc::PRIO_PROCESS, 0);
        let known = !(now == -1 && *libc::__error() != 0);
        if !known || now < level {
            libc::setpriority(libc::PRIO_PROCESS, 0, level);
        }
    }
}

/// True while a process with this id exists (including one owned by another user).
pub fn alive(pid: i32) -> bool {
    // 0 and negative ids name process groups to `kill`, not one process.
    if pid <= 0 {
        return false;
    }
    // SAFETY: `kill` with signal 0 sends nothing; it only checks that the process exists.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The user's login name, home folder name and the host names, so the results can be checked not to contain them.
pub fn private_names() -> Vec<String> {
    let mut out = Vec::new();
    for key in ["USER", "LOGNAME"] {
        if let Ok(v) = std::env::var(key) {
            out.push(v);
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        && let Some(name) = std::path::Path::new(&home).file_name()
    {
        out.push(name.to_string_lossy().into_owned());
    }
    for host in [
        sysctl("kern.hostname"),
        run("/usr/sbin/scutil", &["--get", "ComputerName"]).unwrap_or_default(),
    ] {
        out.push(host.trim_end_matches(".local").to_string());
        if let Some(short) = host.split('.').next() {
            out.push(short.to_string());
        }
    }
    // Names this short match ordinary text in the results; they are checked by length elsewhere.
    out.retain(|s| s.chars().count() >= 3);
    out.sort();
    out.dedup();
    out
}

/// CPU seconds (user and system) and peak resident bytes of this process.
pub fn rusage() -> (f64, f64) {
    let mut r = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `getrusage` fills the struct we own; on failure it stays zeroed.
    let r = unsafe {
        libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr());
        r.assume_init()
    };
    let secs = |t: libc::timeval| t.tv_sec as f64 + f64::from(t.tv_usec) / 1e6;
    // macOS reports `ru_maxrss` in bytes.
    (secs(r.ru_utime) + secs(r.ru_stime), r.ru_maxrss as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive_and_a_huge_pid_is_not() {
        assert!(alive(std::process::id() as i32));
        assert!(!alive(99_999_999));
        assert!(!alive(0) && !alive(-1));
    }

    #[test]
    fn rusage_counts_cpu_and_memory() {
        let (cpu, rss) = rusage();
        assert!(cpu >= 0.0 && rss > 0.0);
    }

    #[test]
    fn priority_is_raised_but_never_lowered() {
        // Raising the test process's nice level is harmless.
        lower_priority(5);
        // SAFETY: plain query on this process.
        let first = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        assert!(first >= 5);
        lower_priority(1);
        // SAFETY: as above.
        let second = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        assert_eq!(second, first);
    }
}
