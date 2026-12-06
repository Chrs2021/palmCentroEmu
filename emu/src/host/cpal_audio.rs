//! Sound out on Linux and Windows: cpal (ALSA, WASAPI). The emulator pushes 48 kHz stereo frames
//! into a queue the device's callback drains; at most a fifth of a second waits (older frames are
//! dropped, so sound never lags far behind), and silence plays when the queue runs dry. A device
//! without 48 kHz stereo plays at its own rate, the frames stepped to it.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const RATE: u32 = 48_000;

pub struct Speaker {
    queue: Arc<Mutex<VecDeque<[i16; 2]>>>,
    _stream: cpal::Stream,
}

impl Speaker {
    pub fn open() -> Option<Speaker> {
        let dev = cpal::default_host().default_output_device()?;
        let fitting = dev.supported_output_configs().ok()?.find(|c| c.channels() == 2 && c.min_sample_rate().0 <= RATE && c.max_sample_rate().0 >= RATE);
        let (config, format) = match fitting {
            Some(c) => {
                let f = c.sample_format();
                (c.with_sample_rate(cpal::SampleRate(RATE)).config(), f)
            }
            None => {
                let d = dev.default_output_config().ok()?;
                (d.config(), d.sample_format())
            }
        };
        let queue = Arc::new(Mutex::new(VecDeque::with_capacity(RATE as usize)));
        let step = RATE as f64 / config.sample_rate.0 as f64;
        let q = queue.clone();
        let stream = match format {
            cpal::SampleFormat::F32 => build(&dev, &config, q, step, |v| v as f32 / 32768.0),
            cpal::SampleFormat::I16 => build(&dev, &config, q, step, |v| v),
            cpal::SampleFormat::U16 => build(&dev, &config, q, step, |v| (v as i32 + 32768) as u16),
            _ => None,
        }?;
        stream.play().ok()?;
        Some(Speaker { queue, _stream: stream })
    }

    pub fn push(&mut self, frames: &[[i16; 2]]) {
        let Ok(mut q) = self.queue.lock() else { return };
        q.extend(frames.iter().copied());
        let cap = RATE as usize / 5;
        if q.len() > cap {
            let extra = q.len() - cap;
            q.drain(..extra);
        }
    }
}

/// The device's stream: each of its frames takes the queue's next one (`step` queue frames a
/// device frame), every channel past the second given the right one.
fn build<T: cpal::SizedSample + Send + 'static>(dev: &cpal::Device, config: &cpal::StreamConfig, queue: Arc<Mutex<VecDeque<[i16; 2]>>>, step: f64, conv: fn(i16) -> T) -> Option<cpal::Stream> {
    let channels = config.channels as usize;
    let (mut pos, mut cur) = (0.0f64, [0i16; 2]);
    dev.build_output_stream(
        config,
        move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            let Ok(mut q) = queue.lock() else { return };
            for frame in out.chunks_mut(channels) {
                pos += step;
                while pos >= 1.0 {
                    pos -= 1.0;
                    cur = q.pop_front().unwrap_or([0, 0]);
                }
                for (i, s) in frame.iter_mut().enumerate() {
                    *s = conv(cur[i.min(1)]);
                }
            }
        },
        |e| eprintln!("palm-emu: sound: {e}"),
        None,
    )
    .ok()
}
