use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::DeviceTrait;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMOPTIONS_RAW, AudioCategory_Other, AudioClientProperties, IAudioCaptureClient,
    IAudioClient, IAudioClient2, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::{GUID, HSTRING, Interface};

use super::{AudioError, AudioInput, DeviceSwap, Glitches, InputStream};

pub(super) struct RawInput {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for RawInput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("Windows RAW radio capture thread panicked");
        }
    }
}

#[derive(Clone, Copy)]
enum Encoding {
    Float32,
    Pcm16,
    Pcm32,
}

impl Encoding {
    fn sample(self, bytes: &[u8]) -> f32 {
        match self {
            Self::Float32 => f32::from_le_bytes(bytes[..4].try_into().unwrap()),
            Self::Pcm16 => i16::from_le_bytes(bytes[..2].try_into().unwrap()) as f32 / 32768.0,
            Self::Pcm32 => i32::from_le_bytes(bytes[..4].try_into().unwrap()) as f32 / 2147483648.0,
        }
    }
}

struct Com;

impl Com {
    fn init() -> Result<Self, String> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(|e| e.to_string())? };
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct MixFormat(*mut WAVEFORMATEX);

impl Drop for MixFormat {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

fn encoding(format: *const WAVEFORMATEX) -> Result<(Encoding, usize, u16, u32), String> {
    let f = unsafe { format.read_unaligned() };
    let (tag, valid_bits) = match f.wFormatTag {
        0xfffe if f.cbSize >= 22 => {
            let ext = unsafe { format.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
            let sub = ext.SubFormat;
            let bits = unsafe { ext.Samples.wValidBitsPerSample };
            let pcm = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
            let float = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
            (
                if sub == pcm {
                    1
                } else if sub == float {
                    3
                } else {
                    0
                },
                bits,
            )
        }
        tag => (tag, f.wBitsPerSample),
    };
    let bytes = usize::from(f.wBitsPerSample / 8);
    if f.nChannels == 0 || f.nBlockAlign as usize != bytes * f.nChannels as usize {
        return Err("unsupported RAW capture frame layout".into());
    }
    let kind = match (tag, f.wBitsPerSample, valid_bits) {
        (3, 32, 32) => Encoding::Float32,
        (1, 16, 16) => Encoding::Pcm16,
        (1, 32, 1..=32) => Encoding::Pcm32,
        _ => {
            let bits = f.wBitsPerSample;
            return Err(format!("unsupported RAW capture format: tag {tag}, {bits} bits"));
        }
    };
    Ok((kind, bytes, f.nChannels, f.nSamplesPerSec))
}

pub(super) fn start(
    device: &cpal::Device,
    label: &str,
    preferred_rate: u32,
    require_rate: bool,
    swap: Option<DeviceSwap>,
) -> Result<(AudioInput, rtrb::Consumer<f32>), AudioError> {
    let id = device.id().map_err(|e| AudioError::Raw(e.to_string()))?.id().to_owned();
    let (producer, consumer) = rtrb::RingBuffer::new(preferred_rate as usize);
    let stop = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicU64::new(0));
    let glitches = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let worker_stop = stop.clone();
    let worker_dropped = dropped.clone();
    let worker_glitches = glitches.clone();
    let worker_failed = failed.clone();
    let label = label.to_owned();
    let thread = thread::Builder::new()
        .name("radio-wasapi-raw".into())
        .spawn(move || {
            let glitch_log = Glitches::new(worker_glitches, true);
            let result = run(
                &id,
                &label,
                preferred_rate,
                require_rate,
                producer,
                &worker_stop,
                &worker_dropped,
                &glitch_log,
                &ready_tx,
            );
            if let Err(error) = result {
                worker_failed.store(true, Ordering::Relaxed);
                tracing::warn!("Windows RAW radio capture failed: {error}");
                let _ = ready_tx.send(Err(error));
            }
        })
        .map_err(|e| AudioError::Raw(e.to_string()))?;
    let info = match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(info)) => info,
        Ok(Err(e)) => {
            if thread.join().is_err() {
                tracing::warn!("Windows RAW radio capture thread panicked");
            }
            return Err(AudioError::Raw(e));
        }
        Err(e) => {
            stop.store(true, Ordering::Relaxed);
            return Err(AudioError::Raw(format!("startup: {e}")));
        }
    };
    Ok((
        AudioInput {
            _stream: InputStream::Raw(RawInput { stop, thread: Some(thread) }),
            sample_rate: f64::from(info.0),
            channels: info.1,
            swap,
            processing_warning: None,
            dropped,
            glitches,
            failed,
        },
        consumer,
    ))
}

#[allow(clippy::too_many_arguments)]
fn run(
    id: &str,
    label: &str,
    preferred_rate: u32,
    require_rate: bool,
    mut producer: rtrb::Producer<f32>,
    stop: &AtomicBool,
    dropped: &AtomicU64,
    glitches: &Glitches,
    ready: &mpsc::Sender<Result<(u32, u16), String>>,
) -> Result<(), String> {
    let _com = Com::init()?;
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let device = enumerator.GetDevice(&HSTRING::from(id)).map_err(|e| e.to_string())?;
        let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
        let props = AudioClientProperties {
            cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
            bIsOffload: false.into(),
            eCategory: AudioCategory_Other,
            Options: AUDCLNT_STREAMOPTIONS_RAW,
        };
        client.SetClientProperties(&props).map_err(|e| e.to_string())?;
        let base: IAudioClient = client.cast().map_err(|e| e.to_string())?;
        let format = MixFormat(base.GetMixFormat().map_err(|e| e.to_string())?);
        if format.0.is_null() {
            return Err("RAW capture returned no mix format".into());
        }
        let (kind, bytes, channels, rate) = encoding(format.0)?;
        if require_rate && rate != preferred_rate {
            return Err(format!(
                "RAW capture uses {rate} Hz, not the required {preferred_rate} Hz"
            ));
        }
        base.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 500_000, 0, format.0, None)
            .map_err(|e| e.to_string())?;
        let capture: IAudioCaptureClient = base.GetService().map_err(|e| e.to_string())?;
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        base.Start().map_err(|e| e.to_string())?;
        tracing::info!(
            rate,
            channels,
            device = label,
            "radio audio input running in Windows RAW mode"
        );
        if ready.send(Ok((rate, channels))).is_err() {
            base.Stop().map_err(|e| e.to_string())?;
            return Ok(());
        }
        while !stop.load(Ordering::Relaxed) {
            while !stop.load(Ordering::Relaxed)
                && capture.GetNextPacketSize().map_err(|e| e.to_string())? > 0
            {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|e| e.to_string())?;
                if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                    glitches.on_glitch("radio audio input", label);
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                if !silent && data.is_null() && frames != 0 {
                    capture.ReleaseBuffer(frames).map_err(|e| e.to_string())?;
                    return Err("RAW capture returned a null audio buffer".into());
                }
                let len = frames as usize * channels as usize * bytes;
                let samples = if silent || len == 0 {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(data, len)
                };
                let stride = channels as usize * bytes;
                let mut lost = 0;
                for frame in 0..frames as usize {
                    let value = if silent { 0.0 } else { kind.sample(&samples[frame * stride..]) };
                    if producer.push(value).is_err() {
                        lost += 1;
                    }
                }
                dropped.fetch_add(lost, Ordering::Relaxed);
                capture.ReleaseBuffer(frames).map_err(|e| e.to_string())?;
            }
            thread::sleep(Duration::from_millis(5));
        }
        base.Stop().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(tag: u16, bits: u16, channels: u16) -> WAVEFORMATEX {
        WAVEFORMATEX {
            wFormatTag: tag,
            nChannels: channels,
            nSamplesPerSec: 48_000,
            nBlockAlign: channels * (bits / 8),
            wBitsPerSample: bits,
            ..Default::default()
        }
    }

    #[test]
    fn raw_formats_convert_samples_and_reject_invalid_layouts() {
        let float = format(3, 32, 2);
        let (kind, bytes, channels, rate) = encoding(&float).unwrap();
        assert_eq!((bytes, channels, rate), (4, 2, 48_000));
        assert_eq!(kind.sample(&0.25_f32.to_le_bytes()), 0.25);

        let pcm = format(1, 16, 1);
        let (kind, _, _, _) = encoding(&pcm).unwrap();
        assert_eq!(kind.sample(&i16::MIN.to_le_bytes()), -1.0);
        assert_eq!(kind.sample(&0_i16.to_le_bytes()), 0.0);

        let mut invalid = format(1, 16, 2);
        invalid.nBlockAlign = 2;
        assert!(encoding(&invalid).is_err());
        assert!(encoding(&format(1, 24, 1)).is_err());
        assert!(encoding(&format(3, 32, 0)).is_err());
    }

    #[test]
    fn raw_extensible_pcm_uses_left_aligned_valid_bits() {
        let mut ext = WAVEFORMATEXTENSIBLE::default();
        ext.Format = format(0xfffe, 32, 1);
        ext.Format.cbSize = 22;
        ext.Samples.wValidBitsPerSample = 24;
        ext.SubFormat = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
        let (kind, _, _, _) = encoding(&ext.Format).unwrap();
        assert_eq!(kind.sample(&i32::MIN.to_le_bytes()), -1.0);
        ext.SubFormat = GUID::from_u128(42);
        assert!(encoding(&ext.Format).is_err());
    }

    #[test]
    fn dropping_raw_input_stops_and_joins_worker() {
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_finished = finished.clone();
        let thread = thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                thread::yield_now();
            }
            worker_finished.store(true, Ordering::Relaxed);
        });
        drop(RawInput { stop, thread: Some(thread) });
        assert!(finished.load(Ordering::Relaxed));
    }
}
