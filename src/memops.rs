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
pub unsafe extern "C" fn memset(dest: *mut u8, byte: i32, n: usize) -> *mut u8 {
    let mut i = 0usize;
    while i < n {
        core::ptr::write_volatile(dest.add(i), byte as u8);
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memcpy(dest: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let mut i = 0usize;
    while i < n {
        core::ptr::write_volatile(dest.add(i), core::ptr::read_volatile(src.add(i)));
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dest: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if dest < src as *mut u8 {
        memcpy(dest, src, n);
    } else {
        let mut i = n;
        while i > 0 {
            i -= 1;
            core::ptr::write_volatile(dest.add(i), core::ptr::read_volatile(src.add(i)));
        }
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = (core::ptr::read_volatile(a.add(i)), core::ptr::read_volatile(b.add(i)));
        if x != y {
            return x as i32 - y as i32;
        }
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    memcmp(a, b, n)
}

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
    let mut i = 0usize;
    while core::ptr::read_volatile(s.add(i)) != 0 {
        i += 1;
    }
    i
}
