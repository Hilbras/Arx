//! Freestanding C ABI memory routines.
//!
//! With `-C relocation-model=static`, LLVM emits calls to `memset`/`memcpy`/
//! `memmove` for composite stores (e.g. zeroing `PageTable::entries`). In a
//! `no_std` kernel nothing supplies them — compiler_builtins would, but its
//! dispatch reads a function-pointer slot that our boot never initializes,
//! so any call lands at address 0 (observed as #GP jumping to a page-table
//! entry value). Defining them here at the crate root guarantees the linker
//! binds every `memset`/`memcpy` reference to real code.

#[no_mangle]
pub unsafe extern "C" fn memset(dest: *mut core::ffi::c_void, byte: i32, n: usize) -> *mut core::ffi::c_void {
    let mut i = 0usize;
    let d = dest as *mut u8;
    while i < n {
        core::ptr::write_volatile(d.add(i), byte as u8);
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memcpy(dest: *mut core::ffi::c_void, src: *const core::ffi::c_void, n: usize) -> *mut core::ffi::c_void {
    let mut i = 0usize;
    let (d, s) = (dest as *mut u8, src as *const u8);
    while i < n {
        core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dest: *mut core::ffi::c_void, src: *const core::ffi::c_void, n: usize) -> *mut core::ffi::c_void {
    if dest < src as *mut core::ffi::c_void {
        memcpy(dest, src, n);
    } else {
        let (d, s) = (dest as *mut u8, src as *const u8);
        let mut i = n;
        while i > 0 {
            i -= 1;
            core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
        }
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const core::ffi::c_void, b: *const core::ffi::c_void, n: usize) -> i32 {
    let (a, b) = (a as *const u8, b as *const u8);
    for i in 0..n {
        let (x, y) = (core::ptr::read_volatile(a.add(i)), core::ptr::read_volatile(b.add(i)));
        if x != y {
            return x as i32 - y as i32;
        }
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const core::ffi::c_void, b: *const core::ffi::c_void, n: usize) -> i32 {
    memcmp(a, b, n)
}

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const core::ffi::c_char) -> usize {
    let s = s as *const u8;
    let mut i = 0usize;
    while core::ptr::read_volatile(s.add(i)) != 0 {
        i += 1;
    }
    i
}
