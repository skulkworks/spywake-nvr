//! What this computer is called, which the apps name the server by until a person gives it a name.

/// The longest name passed on, in characters: what the apps keep of a typed one.
const LONGEST: usize = 128;

/// The name in System Settings, General, About on a Mac ("M4 Mac mini"), and the host name elsewhere. Read once, at start.
#[cfg(target_os = "linux")]
pub fn read() -> Option<String> {
    // From the kernel: many distributions and container images don't have the `hostname` command.
    clean(&std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?)
}

/// The name in System Settings, General, About on a Mac ("M4 Mac mini"), and the host name elsewhere. Read once, at start.
#[cfg(not(target_os = "linux"))]
pub fn read() -> Option<String> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("/usr/sbin/scutil");
        command.args(["--get", "ComputerName"]);
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = std::process::Command::new("hostname");
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| clean(&String::from_utf8_lossy(&output.stdout)))?
}

/// One line without control characters or space around it, or nothing when that leaves nothing.
fn clean(text: &str) -> Option<String> {
    let line: String = text
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(LONGEST)
        .collect();
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_linux_computer_has_the_name_the_kernel_knows() {
        let mut name = [0u8; 256];
        // SAFETY: the buffer is writable for the length given.
        assert_eq!(
            unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) },
            0
        );
        let name = std::ffi::CStr::from_bytes_until_nul(&name).unwrap();
        assert_eq!(read().as_deref(), name.to_str().ok());
    }

    #[test]
    fn a_name_is_one_clean_line_or_none() {
        assert_eq!(clean("M4 Mac mini\n").as_deref(), Some("M4 Mac mini"));
        assert_eq!(clean(" \n"), None);
        assert_eq!(clean(&"a".repeat(200)).map(|n| n.len()), Some(LONGEST));
    }
}
