//! Makes glibc give memory back.
//!
//! glibc keeps a pool of memory for nearly every thread, and once a large block has been freed it takes the next ones from
//! those pools too, where they are rarely returned to the system. With nine cameras the server used 54 MB of its heap a
//! minute after a start and held 262; two hours later it had grown to 1 GB.

/// Pools shared by all threads.
const POOLS: libc::c_int = 4;
/// A block of this size or more goes back to the system when it is freed. Lower than this costs processor time: the
/// buffers of every decoded picture would be fetched from the system again.
const OWN_BLOCK: libc::c_int = 1 << 20;
/// Free memory at the end of a pool above this goes back too.
const SPARE: libc::c_int = 16 << 20;

/// Call it first thing in `main`: it only limits pools that threads have yet to ask for.
#[allow(unsafe_code)]
pub fn hold_less() {
    for (setting, value) in [
        (libc::M_ARENA_MAX, POOLS),
        (libc::M_MMAP_THRESHOLD, OWN_BLOCK),
        (libc::M_TRIM_THRESHOLD, SPARE),
    ] {
        // SAFETY: `mallopt` takes two numbers and locks what it changes. A refusal leaves glibc's own setting.
        unsafe { libc::mallopt(setting, value) };
    }
}

#[cfg(test)]
mod tests {
    /// By default a large block that was freed makes glibc take the next ones from its pools. A block with memory of its own
    /// starts 16 bytes into a page.
    #[test]
    fn a_large_block_gets_its_own_memory_after_a_larger_one_was_freed() {
        super::hold_less();
        drop(std::hint::black_box(vec![1u8; 24 << 20]));
        let blocks: Vec<Vec<u8>> = (0..4)
            .map(|_| std::hint::black_box(vec![1u8; 2 << 20]))
            .collect();
        assert!(blocks.iter().all(|b| b.as_ptr() as usize % 4096 == 16));
    }
}
