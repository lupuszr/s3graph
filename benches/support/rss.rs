pub fn rss() -> u64 {
    // SAFETY: getrusage initializes this POD value on success.
    unsafe {
        let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr()), 0);
        let n = r.assume_init().ru_maxrss as u64;
        if cfg!(target_os = "macos") {
            n
        } else {
            n * 1024
        }
    }
}
