//! Process-local memory allocator collection helpers.

/// Returns freed Rust and C heap pages to the operating system where the
/// platform allocator supports eager collection.
#[cfg_attr(
	not(target_os = "linux"),
	expect(clippy::missing_const_for_fn, reason = "Linux body invokes FFI allocator collection")
)]
pub fn collect() {
	#[cfg(target_os = "linux")]
	{
		// SAFETY: `mi_collect(true)` is thread-safe and reclaims unused
		// mimalloc segments back to the OS.
		unsafe { libmimalloc_sys::mi_collect(true) };
		#[cfg(target_env = "gnu")]
		{
			// SAFETY: `malloc_trim(0)` is thread-safe and returns free pages
			// at the top of glibc arenas (C/GPU libraries) to the OS.
			unsafe { libc::malloc_trim(0) };
		}
	}
}
