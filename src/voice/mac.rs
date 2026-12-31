//! The Mac's default microphone and speakers, through cpal.

use super::device::{Device, Devices, Signs};
use super::ring::{Reader, Writer, ring};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, SampleFormat, SupportedStreamConfig};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub struct Mac;

/// A third of a second at 48 kHz in stereo: far more than is ever waiting.
const ROOM: usize = 1 << 15;

/// The device's channels and rate. Core Audio gives f32 for every device.
fn shape(config: &SupportedStreamConfig) -> Result<(usize, u32), String> {
    match (config.sample_format(), usize::from(config.channels())) {
        (SampleFormat::F32, channels @ 1..) => Ok((channels, config.sample_rate())),
        (format, channels) => Err(format!("it has {channels} channels of {format}, not of f32")),
    }
}

/// cpal calls this from its own threads, a callback's among them, so it only leaves a sign. A
/// new default speaker is followed by the system itself; anything but that and a late callback
/// means opening the device again.
fn on_error(signs: &Arc<Signs>) -> impl FnMut(cpal::Error) + Send + 'static {
    let signs = signs.clone();
    move |e| {
        use ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
        if !matches!(e.kind(), DeviceChanged | RealtimeDenied | Xrun) {
            signs.gone.store(true, Ordering::Relaxed);
        }
    }
}

impl Devices for Mac {
    fn microphone(&self) -> Result<Device<Reader>, String> {
        let device = cpal::default_host().default_input_device().ok_or("this Mac has none")?;
        let config = device.default_input_config().map_err(|e| e.to_string())?;
        let (channels, rate) = shape(&config)?;
        #[expect(clippy::cast_precision_loss, reason = "a device has few channels")]
        let share = 1.0 / channels as f32;
        let (mut to, sound) = ring(ROOM);
        let signs = Arc::new(Signs::default());
        let said = signs.clone();
        let stream = device
            .build_input_stream::<f32, _, _>(
                config.config(),
                move |heard, info| {
                    let at = info.timestamp();
                    said.called(at.callback.duration_since(at.capture));
                    for frame in heard.chunks_exact(channels) {
                        if !to.push(frame.iter().sum::<f32>() * share) {
                            said.short.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                },
                on_error(&signs),
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Device { rate, sound, signs, _open: Box::new(stream) })
    }

    fn speakers(&self) -> Result<Device<Writer>, String> {
        let device = cpal::default_host().default_output_device().ok_or("this Mac has none")?;
        let config = device.default_output_config().map_err(|e| e.to_string())?;
        let (channels, rate) = shape(&config)?;
        let (sound, mut from) = ring(ROOM);
        let signs = Arc::new(Signs::default());
        let said = signs.clone();
        // The first calls come before there's anything to play.
        let mut begun = false;
        let stream = device
            .build_output_stream::<f32, _, _>(
                config.config(),
                move |out, info| {
                    let at = info.timestamp();
                    said.called(at.playback.duration_since(at.callback));
                    said.most.fetch_max(out.len() / channels, Ordering::Relaxed);
                    out.fill(0.0);
                    for frame in out.chunks_exact_mut(channels) {
                        let Some([left, right]) = from.pop_frame() else {
                            said.short.fetch_add(usize::from(begun), Ordering::Relaxed);
                            break;
                        };
                        begun = true;
                        if let [l, r, ..] = frame {
                            (*l, *r) = (left, right);
                        } else {
                            frame[0] = f32::midpoint(left, right);
                        }
                    }
                },
                on_error(&signs),
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Device { rate, sound, signs, _open: Box::new(stream) })
    }
}
