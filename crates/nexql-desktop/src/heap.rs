//! Hands freed heap pages back to the OS after large result sets go away.

/// Runs glibc `malloc_trim(0)` on a detached background thread so the UI never
/// blocks waiting for the allocator. A no-op off glibc.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn trim() {
    let _ = std::thread::Builder::new()
        .name("malloc-trim".into())
        .spawn(|| {
            // SAFETY: `malloc_trim` is glibc's allocator API for releasing
            // free heap pages at the top of the heap. It only takes glibc's
            // own arena locks, and this thread makes no other calls.
            unsafe {
                malloc_trim(0);
            }
        });
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn trim() {}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn malloc_trim(pad: usize) -> i32;
}
