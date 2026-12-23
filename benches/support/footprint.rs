#[cfg(target_os = "macos")]
pub fn footprint() -> Option<u64> {
    // SAFETY: the kernel fills a version-matched structure for this process.
    unsafe {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::uninit();
        let status = libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            info.as_mut_ptr().cast(),
        );
        (status == 0).then(|| info.assume_init().ri_lifetime_max_phys_footprint)
    }
}
#[cfg(not(target_os = "macos"))]
pub fn footprint() -> Option<u64> {
    None
}
