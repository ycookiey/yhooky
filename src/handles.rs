//! The standard handles of this process.

/// Keeps the processes this one starts from getting its standard handles.
///
/// A child started on Windows gets every inheritable handle, the pipes the
/// hook answers on among them, and whoever reads those pipes waits until
/// the child ends. A check left running at the time limit may have a child
/// (git) that outlives this process: with the pipes, the answer given in
/// time would still be waited for until that child ends.
#[cfg(windows)]
pub fn keep_from_children() {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    }
    const STD_HANDLES: [u32; 3] = [-10i32 as u32, -11i32 as u32, -12i32 as u32];
    const HANDLE_FLAG_INHERIT: u32 = 1;

    for which in STD_HANDLES {
        // SAFETY: plain calls on this process's standard handles.
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() && handle as isize != -1 {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// Elsewhere a child's standard streams are set as it starts, and it gets
/// no other of this process's.
#[cfg(not(windows))]
pub fn keep_from_children() {}
