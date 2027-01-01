//! What a decode host (decodehost.rs) gives up before it reads a file, so that a bug in a decoder is harder to turn into
//! an attack: it can't start programs, take in code from other programs' hooks, or load DLLs from the network. None of it
//! can be taken back while the process runs. It can still read and write whatever Looker can: this isn't a sandbox.

use windows::Win32::System::Threading::{PROCESS_MITIGATION_POLICY, ProcessChildProcessPolicy, ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy, SetProcessMitigationPolicy};

/// Each policy and its flags (winnt.h: every one of their structures is a single DWORD).
const POLICIES: [(PROCESS_MITIGATION_POLICY, u32); 3] = [
    // NoChildProcessCreation
    (ProcessChildProcessPolicy, 1),
    // DisableExtensionPoints: AppInit DLLs, window hooks, old input methods.
    (ProcessExtensionPointDisablePolicy, 1),
    // NoRemoteImages, NoLowMandatoryLabelImages
    (ProcessImageLoadPolicy, 0b11),
];
// ProcessDynamicCodePolicy (no memory that's written and then run) isn't here: graphics drivers make code as they go, and
// Windows' HEIC decoder doesn't work with it (another one steps in, whose pixels differ).

/// Locks this process down; the trace says what Windows refused (an older one without a policy goes on without it).
pub fn lock() {
    for (policy, flags) in POLICIES {
        if let Err(e) = unsafe { SetProcessMitigationPolicy(policy, &flags as *const u32 as *const _, 4) } {
            crate::trace::mark(format!("decode host: policy {} not set: {e}", policy.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessMitigationPolicy};

    /// It locks the test's own process, so it runs alone: `cargo test -- --ignored locks_this_process`.
    #[test]
    #[ignore]
    fn locks_this_process() {
        let starts = || std::process::Command::new("cmd").args(["/c", "exit 0"]).status().is_ok();
        assert!(starts());
        lock();
        assert!(!starts());
        for (policy, flags) in POLICIES {
            let mut now = 0u32;
            unsafe { GetProcessMitigationPolicy(GetCurrentProcess(), policy, &mut now as *mut u32 as *mut _, 4).unwrap() };
            assert_eq!(now & flags, flags, "policy {}", policy.0);
        }
    }
}
