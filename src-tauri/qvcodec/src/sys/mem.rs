//! 帧缓冲内存：走 OS 的虚拟内存接口，而不是 Vec。
//!
//! 为什么不用 Vec：
//! - 4K 一帧 I420 约 12.4 MB，反复分配会触发堆碎片与缺页抖动；
//! - `VirtualAlloc` / `mmap` 天然页对齐，便于后续做零拷贝与 SIMD 对齐访问；
//! - 分配失败能立刻拿到 null，而不是像 Vec 一样直接 abort。
//!
//! 注意：对齐参数只保证 64 字节（虚拟内存页对齐远大于它）。目前编解码
//! 内核只要求 64 字节对齐。

use std::ptr::NonNull;

/// 页对齐缓冲区，按字节访问。生命周期结束自动归还给操作系统。
#[derive(Debug)]
pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    len: usize,
}

// 缓冲区只包含裸内存，不含 Rust 引用，跨线程移动是安全的；
// 并发读写仍需上层保证（编解码器按帧串行处理）。
unsafe impl Send for AlignedBuffer {}
unsafe impl Sync for AlignedBuffer {}

impl AlignedBuffer {
    /// 分配 `len` 字节并清零。分配失败直接 panic（与 Vec 的 OOM 行为一致）。
    pub fn zeroed(len: usize, align: usize) -> Self {
        assert!(len > 0, "AlignedBuffer: zero length");
        assert!(align.is_power_of_two() && align <= 65536, "bad alignment");
        let ptr = imp::alloc(len)
            .unwrap_or_else(|| panic!("AlignedBuffer: OS allocation of {len} bytes failed"));
        unsafe {
            std::ptr::write_bytes(ptr.as_ptr(), 0, len);
        }
        Self { ptr, len }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        imp::free(self.ptr.as_ptr(), self.len);
    }
}

#[cfg(windows)]
mod imp {
    use core::ffi::c_void;
    use std::ptr::NonNull;

    const MEM_COMMIT: u32 = 0x0000_1000;
    const MEM_RESERVE: u32 = 0x0000_2000;
    const MEM_RELEASE: u32 = 0x0000_8000;
    const PAGE_READWRITE: u32 = 0x04;

    unsafe extern "system" {
        fn VirtualAlloc(
            lp_address: *mut c_void,
            dw_size: usize,
            fl_allocation_type: u32,
            fl_protect: u32,
        ) -> *mut c_void;
        fn VirtualFree(lp_address: *mut c_void, dw_size: usize, dw_free_type: u32) -> i32;
    }

    pub fn alloc(len: usize) -> Option<NonNull<u8>> {
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null_mut(),
                len,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        NonNull::new(p as *mut u8)
    }

    pub fn free(ptr: *mut u8, _len: usize) {
        unsafe {
            VirtualFree(ptr as *mut c_void, 0, MEM_RELEASE);
        }
    }
}

#[cfg(unix)]
mod imp {
    use core::ffi::c_void;
    use std::ptr::NonNull;

    const PROT_READ: i32 = 0x1;
    const PROT_WRITE: i32 = 0x2;
    const MAP_PRIVATE: i32 = 0x02;
    // Linux/Android 的 MAP_ANONYMOUS 是 0x20，macOS/iOS 是 0x1000。
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const MAP_ANONYMOUS: i32 = 0x20;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    const MAP_ANONYMOUS: i32 = 0x1000;

    #[cfg(target_pointer_width = "64")]
    type OffT = i64;
    #[cfg(target_pointer_width = "32")]
    type OffT = i32;

    unsafe extern "C" {
        fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: OffT,
        ) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
    }

    pub fn alloc(len: usize) -> Option<NonNull<u8>> {
        let p = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0 as OffT,
            )
        };
        if p as isize == -1 {
            None
        } else {
            NonNull::new(p as *mut u8)
        }
    }

    pub fn free(ptr: *mut u8, len: usize) {
        unsafe {
            munmap(ptr as *mut c_void, len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AlignedBuffer;

    #[test]
    fn alloc_zeroed_and_write() {
        let mut b = AlignedBuffer::zeroed(4096, 64);
        assert!(b.as_slice().iter().all(|&v| v == 0));
        b.as_mut_slice()[0] = 7;
        b.as_mut_slice()[4095] = 9;
        assert_eq!(b.as_slice()[0], 7);
        assert_eq!(b.as_slice()[4095], 9);
    }
}
