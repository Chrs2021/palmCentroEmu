//! Sound out on the Mac: an AudioToolbox output queue (48 kHz, 16-bit stereo) fed from a
//! shared buffer, with no crates.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

pub const RATE: u32 = 48000;
const FRAMES_PER_BUFFER: u32 = 1024;
const BUFFERS: usize = 3;
/// drop the oldest audio past this much buffered (guest ahead of the speaker)
const MAX_FRAMES: usize = RATE as usize / 4;

#[repr(C)]
struct Asbd {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

#[repr(C)]
struct AqBuffer {
    capacity: u32,
    data: *mut c_void,
    size: u32,
    user: *mut c_void,
    pd_capacity: u32,
    pd: *mut c_void,
    pd_count: u32,
}

type AqRef = *mut c_void;
type Callback = extern "C" fn(*mut c_void, AqRef, *mut AqBuffer);

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewOutput(fmt: *const Asbd, cb: Callback, user: *mut c_void, run_loop: *const c_void, mode: *const c_void, flags: u32, out: *mut AqRef) -> i32;
    fn AudioQueueAllocateBuffer(q: AqRef, size: u32, out: *mut *mut AqBuffer) -> i32;
    fn AudioQueueEnqueueBuffer(q: AqRef, b: *mut AqBuffer, n: u32, pd: *const c_void) -> i32;
    fn AudioQueueStart(q: AqRef, at: *const c_void) -> i32;
    fn AudioQueueDispose(q: AqRef, immediate: u8) -> i32;
}

type Shared = Mutex<VecDeque<[i16; 2]>>;

extern "C" fn fill(user: *mut c_void, q: AqRef, b: *mut AqBuffer) {
    // SAFETY: `user` is the Arc's pointer, kept alive by `Speaker` until the queue is disposed;
    // `b` is a buffer AudioToolbox hands back to us
    unsafe {
        let shared = &*(user as *const Shared);
        let buf = &mut *b;
        let out = std::slice::from_raw_parts_mut(buf.data as *mut i16, (buf.capacity / 2) as usize);
        let mut q_ = shared.lock().unwrap();
        for f in out.chunks_exact_mut(2) {
            let s = q_.pop_front().unwrap_or([0, 0]);
            f[0] = s[0];
            f[1] = s[1];
        }
        buf.size = buf.capacity;
        AudioQueueEnqueueBuffer(q, b, 0, std::ptr::null());
    }
}

pub struct Speaker {
    q: AqRef,
    shared: Arc<Shared>,
}

impl Speaker {
    pub fn open() -> Option<Speaker> {
        let fmt = Asbd {
            sample_rate: RATE as f64,
            format_id: u32::from_be_bytes(*b"lpcm"),
            format_flags: 0x4 | 0x8, // signed integer, packed
            bytes_per_packet: 4,
            frames_per_packet: 1,
            bytes_per_frame: 4,
            channels: 2,
            bits: 16,
            reserved: 0,
        };
        let shared: Arc<Shared> = Arc::new(Mutex::new(VecDeque::new()));
        let mut q: AqRef = std::ptr::null_mut();
        // SAFETY: plain AudioToolbox calls; the user pointer stays valid while `shared` lives
        unsafe {
            if AudioQueueNewOutput(&fmt, fill, Arc::as_ptr(&shared) as *mut c_void, std::ptr::null(), std::ptr::null(), 0, &mut q) != 0 {
                return None;
            }
            for _ in 0..BUFFERS {
                let mut b: *mut AqBuffer = std::ptr::null_mut();
                if AudioQueueAllocateBuffer(q, FRAMES_PER_BUFFER * 4, &mut b) != 0 {
                    AudioQueueDispose(q, 1);
                    return None;
                }
                fill(Arc::as_ptr(&shared) as *mut c_void, q, b);
            }
            if AudioQueueStart(q, std::ptr::null()) != 0 {
                AudioQueueDispose(q, 1);
                return None;
            }
        }
        Some(Speaker { q, shared })
    }

    /// Queue frames at 48 kHz.
    pub fn push(&mut self, frames: &[[i16; 2]]) {
        let mut q = self.shared.lock().unwrap();
        q.extend(frames.iter().copied());
        while q.len() > MAX_FRAMES {
            q.pop_front();
        }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        // SAFETY: the queue is ours; disposing it immediately stops the callbacks before
        // `shared` goes
        unsafe {
            AudioQueueDispose(self.q, 1);
        }
    }
}
