//! The microphone permission, which Android asks for at run time and cpal does not.
//!
//! `RECORD_AUDIO` is listed in the manifest, but a "dangerous" permission is only granted once the
//! user says yes in a dialog the activity opens. Until then opening the microphone gives silence
//! or an error, so the speak key checks first and asks.

use jni::objects::JObject;
use jni::{Env, JavaVM, jni_sig, jni_str};

const PERMISSION: &str = "android.permission.RECORD_AUDIO";
/// `PackageManager.PERMISSION_GRANTED`.
const GRANTED: i32 = 0;

/// The running Activity, kept when the app starts. `ndk_context` hands out the Application,
/// which cannot ask for permissions or say what launched the app.
static ACTIVITY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Remember the Activity for the rest of the process. The pointer is a global reference that
/// `android-activity` keeps alive until the app is dropped, which is after `run_native` returns.
pub(crate) fn remember_activity(raw: *mut std::ffi::c_void) {
    ACTIVITY.store(raw as usize, std::sync::atomic::Ordering::Release);
}

pub(crate) fn with_activity<R>(
    f: impl for<'j> FnOnce(&mut Env<'j>, &JObject<'j>) -> jni::errors::Result<R>,
) -> Result<R, String> {
    let ctx = ndk_context::android_context();
    let raw = ACTIVITY.load(std::sync::atomic::Ordering::Acquire) as jni::sys::jobject;
    if ctx.vm().is_null() || raw.is_null() {
        return Err("no Android activity yet".into());
    }
    let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) };
    vm.attach_current_thread(|env: &mut Env<'_>| {
        let activity = unsafe { JObject::from_raw(env, raw) };
        f(env, &activity)
    })
    .map_err(|e| e.to_string())
}

/// Whether the user has let this app use the microphone.
pub fn microphone_allowed() -> bool {
    allowed(PERMISSION)
}

/// Whether the user has granted a permission.
pub fn allowed(permission: &'static str) -> bool {
    with_activity(|env, activity| {
        let name = env.new_string(permission)?;
        env.call_method(
            activity,
            jni_str!("checkSelfPermission"),
            jni_sig!("(Ljava/lang/String;)I"),
            &[(&name).into()],
        )?
        .i()
    })
    .is_ok_and(|r| r == GRANTED)
}

/// Open the system dialog that asks for the microphone. The answer arrives later; the next press
/// of the speak key finds out what it was.
pub fn ask_for_microphone() -> Result<(), String> {
    ask(PERMISSION)
}

/// Open the system dialog that asks for a permission.
pub fn ask(permission: &'static str) -> Result<(), String> {
    with_activity(|env, activity| {
        let string = env.find_class(jni_str!("java/lang/String"))?;
        let name = env.new_string(permission)?;
        let list = env.new_object_array(1, &string, &name)?;
        env.call_method(
            activity,
            jni_str!("requestPermissions"),
            jni_sig!("([Ljava/lang/String;I)V"),
            &[(&list).into(), 1.into()],
        )?;
        Ok(())
    })
}

pub struct VoiceStream {
    _stream: ndk::audio::AudioStream,
    pub rate: u32,
}

pub fn open_voice_stream(
    limit: usize,
    heard: std::sync::Arc<std::sync::Mutex<Vec<f32>>>,
    peak: std::sync::Arc<std::sync::atomic::AtomicU32>,
) -> Result<VoiceStream, String> {
    use ndk::audio::{
        AudioCallbackResult, AudioDirection, AudioFormat, AudioInputPreset, AudioStreamBuilder,
    };
    let stream = AudioStreamBuilder::new()
        .map_err(|e| e.to_string())?
        .direction(AudioDirection::Input)
        .format(AudioFormat::PCM_Float)
        .channel_count(1)
        .sample_rate(super::RATE as i32)
        .input_preset(AudioInputPreset::VoiceRecognition)
        .data_callback(Box::new(move |_, data, frames| {
            let samples =
                unsafe { std::slice::from_raw_parts(data as *const f32, frames as usize) };
            super::native::push(samples, 1, limit, &heard, &peak);
            AudioCallbackResult::Continue
        }))
        .error_callback(Box::new(|_, e| eprintln!("agentbench: microphone stream error: {e}")))
        .open_stream()
        .map_err(|e| format!("microphone: {e}"))?;
    stream.request_start().map_err(|e| format!("microphone: {e}"))?;
    let rate = stream.sample_rate().max(1) as u32;
    Ok(VoiceStream { _stream: stream, rate })
}

pub fn take_headset_presses() -> u32 {
    with_activity(|env, activity| {
        env.call_method(activity, jni_str!("takeHeadset"), jni_sig!("()I"), &[])?.i()
    })
    .unwrap_or(0)
    .max(0) as u32
}

#[cfg(debug_assertions)]
pub fn injected_take() -> Option<Vec<u8>> {
    let path = std::path::Path::new("/data/data/io.v0l.agentbench/files/take.wav");
    let bytes = std::fs::read(path).ok()?;
    std::fs::remove_file(path).ok()?;
    Some(bytes)
}

pub fn audio_focus(on: bool) {
    let _ = with_activity(|env, activity| {
        env.call_method(activity, jni_str!("audioFocus"), jni_sig!("(Z)V"), &[on.into()])?;
        Ok(())
    });
}

pub fn open_file_picker() -> Result<(), String> {
    with_activity(|env, activity| {
        env.call_method(activity, jni_str!("pickFiles"), jni_sig!("()V"), &[])?;
        Ok(())
    })
}

pub struct PickedFile {
    pub name: String,
    pub data: Option<Vec<u8>>,
}

pub fn picker_busy() -> bool {
    with_activity(|env, activity| {
        env.call_method(activity, jni_str!("pickBusy"), jni_sig!("()Z"), &[])?.z()
    })
    .unwrap_or(false)
}

pub fn take_picked() -> Option<PickedFile> {
    with_activity(|env, activity| {
        let got = env
            .call_method(
                activity,
                jni_str!("takePicked"),
                jni_sig!("()Lio/v0l/agentbench/Picked;"),
                &[],
            )?
            .l()?;
        if got.is_null() {
            return Ok(None);
        }
        let name = env
            .call_method(&got, jni_str!("getName"), jni_sig!("()Ljava/lang/String;"), &[])?
            .l()?;
        let name = env.cast_local::<jni::objects::JString>(name)?.try_to_string(env)?;
        let data = env.call_method(&got, jni_str!("getData"), jni_sig!("()[B"), &[])?.l()?;
        let data = if data.is_null() {
            None
        } else {
            let array = env.cast_local::<jni::objects::JByteArray>(data)?;
            Some(env.convert_byte_array(&array)?)
        };
        Ok(Some(PickedFile { name, data }))
    })
    .ok()
    .flatten()
}

pub fn clipboard_file() -> Option<(String, Vec<u8>)> {
    with_activity(|env, activity| {
        let got = env
            .call_method(activity, jni_str!("readClipboard"), jni_sig!("()Lio/v0l/agentbench/Picked;"), &[])?
            .l()?;
        if got.is_null() {
            return Ok(None);
        }
        let name = env
            .call_method(&got, jni_str!("getName"), jni_sig!("()Ljava/lang/String;"), &[])?
            .l()?;
        let name = env.cast_local::<jni::objects::JString>(name)?.try_to_string(env)?;
        let data = env.call_method(&got, jni_str!("getData"), jni_sig!("()[B"), &[])?.l()?;
        if data.is_null() {
            return Ok(None);
        }
        let array = env.cast_local::<jni::objects::JByteArray>(data)?;
        Ok(Some((name, env.convert_byte_array(&array)?)))
    })
    .ok()
    .flatten()
}

pub fn save_download(name: &str, mime: &str, data: &[u8], view: bool) -> Result<(), String> {
    let failure = with_activity(|env, activity| {
        let name = env.new_string(name)?;
        let mime = env.new_string(mime)?;
        let bytes = env.byte_array_from_slice(data)?;
        let out = env
            .call_method(
                activity,
                jni_str!("saveDownload"),
                jni_sig!("(Ljava/lang/String;Ljava/lang/String;[BZ)Ljava/lang/String;"),
                &[(&name).into(), (&mime).into(), (&bytes).into(), view.into()],
            )?
            .l()?;
        env.cast_local::<jni::objects::JString>(out)?.try_to_string(env)
    })?;
    if failure.is_empty() { Ok(()) } else { Err(failure) }
}
