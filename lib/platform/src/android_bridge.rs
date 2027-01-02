//! Cross-platform Android platform bridge with clean desktop stubs.
//!
//! On Android (`target_os = "android"`), every function delegates directly to
//! the JNI methods in [`crate::android::device_bridge`]. On desktop and web
//! targets, safe no-op defaults are returned so callers compile cleanly without
//! target guards at every call site.

/// Structured failure codes returned when starting a full-duplex voice call on
/// Android.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceCallStartError {
	/// Activity is backgrounded, unfocused, or the device screen/keyguard is
	/// locked.
	BackgroundLocked,
	/// Microphone permission (`RECORD_AUDIO`) is not granted yet.
	NoMicPermission,
	/// A voice call is already active.
	AlreadyActive,
	/// Audio subsystem or microphone reservation is unavailable.
	AudioUnavailable(String),
}

impl VoiceCallStartError {
	/// Stable wire/diagnostic identifier matching
	/// `StencilActivity.carlyCallStart()`.
	#[must_use]
	pub fn code(&self) -> &'static str {
		match self {
			Self::BackgroundLocked => "background_locked",
			Self::NoMicPermission => "no_mic_permission",
			Self::AlreadyActive => "already_active",
			Self::AudioUnavailable(_) => "audio_unavailable",
		}
	}
}

impl std::fmt::Display for VoiceCallStartError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::BackgroundLocked => f.write_str("background_locked"),
			Self::NoMicPermission => f.write_str("no_mic_permission"),
			Self::AlreadyActive => f.write_str("already_active"),
			Self::AudioUnavailable(detail) if detail.is_empty() => f.write_str("audio_unavailable"),
			Self::AudioUnavailable(detail) => write!(f, "audio_unavailable: {detail}"),
		}
	}
}

impl std::error::Error for VoiceCallStartError {}

/// Parses the structured status string returned by Android's call starter.
///
/// # Errors
/// Returns the matching [`VoiceCallStartError`] variant for any non-`"ok"`
/// reply.
pub fn parse_voice_call_start(reply: &str) -> Result<(), VoiceCallStartError> {
	match reply.trim() {
		"ok" => Ok(()),
		"background_locked" => Err(VoiceCallStartError::BackgroundLocked),
		"no_mic_permission" => Err(VoiceCallStartError::NoMicPermission),
		"already_active" => Err(VoiceCallStartError::AlreadyActive),
		"audio_unavailable" => Err(VoiceCallStartError::AudioUnavailable(String::new())),
		other => Err(VoiceCallStartError::AudioUnavailable(other.to_owned())),
	}
}

/// Starts a full-duplex voice call on Android and returns a structured status.
///
/// # Errors
/// Returns a [`VoiceCallStartError`] explaining why the call could not start.
pub fn voice_call_start() -> Result<(), VoiceCallStartError> {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::voice_call_start()
	}
	#[cfg(not(target_os = "android"))]
	{
		Err(VoiceCallStartError::AudioUnavailable(String::from("unsupported_platform")))
	}
}

/// Explicitly enables or disables speakerphone override during an active voice
/// call. Default is `false` (strict private headset-only playback).
pub fn voice_call_set_speaker_override(allow: bool) {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::voice_call_set_speaker_override(allow);
	}
	#[cfg(not(target_os = "android"))]
	{
		let _ = allow;
	}
}

/// Returns whether private audio playback is ready (personal headset connected
/// or explicit speaker override enabled) during an active voice call.
#[must_use]
pub fn voice_call_private_audio_ready() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::voice_call_private_audio_ready()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Returns whether a personal headset dropped during the current voice call.
#[must_use]
pub fn voice_call_headset_dropped() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::voice_call_headset_dropped()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Returns whether a personal headset or headphones output (Bluetooth
/// A2DP/SCO/BLE headset, wired headset/headphones, or USB headset) is
/// currently connected on Android, independent of whether a voice call is
/// active. Returns `false` on non-Android platforms.
#[must_use]
pub fn has_personal_headset() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::has_personal_headset()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Returns whether Android Notification Policy (Do Not Disturb bypass) access
/// is granted.
#[must_use]
pub fn dnd_policy_granted() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::dnd_policy_granted()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Returns whether all priority notification channels have `IMPORTANCE_HIGH`
/// and `canBypassDnd() == true`.
#[must_use]
pub fn channels_bypass_dnd_ready() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::channels_bypass_dnd_ready()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Returns whether the Android `NotificationListenerService` is enabled.
#[must_use]
pub fn notification_listener_enabled() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::notification_listener_enabled()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Atomically writes the HTTPS widget relay config (`0600`) in app-private
/// storage.
#[must_use]
pub fn save_widget_relay_config(url: &str, token: &str) -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::save_widget_relay_config(url, token)
	}
	#[cfg(not(target_os = "android"))]
	{
		let _ = (url, token);
		false
	}
}

/// Removes the provisioned widget relay config from app-private storage.
#[must_use]
pub fn clear_widget_relay_config() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::clear_widget_relay_config()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Returns whether a valid widget relay configuration is currently provisioned.
#[must_use]
pub fn has_widget_relay_config() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::has_widget_relay_config()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Requests an immediate snapshot push to the configured widget relay.
pub fn push_widget_relay_now() {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::push_widget_relay_now();
	}
}

#[cfg(target_os = "android")]
pub use crate::android::device_bridge::{open_g2_replay, poll_g2_replay};

/// Returns the structured Android / HyperOS health-check JSON snapshot.
#[must_use]
pub fn android_health_json() -> String {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::android_health_json()
	}
	#[cfg(not(target_os = "android"))]
	{
		String::from("{}")
	}
}

/// Opens the OEM / HyperOS autostart settings page (falling back to app
/// details).
#[must_use]
pub fn open_autostart_settings() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::open_autostart_settings()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Opens Android's Notification Listener settings screen.
#[must_use]
pub fn open_notification_listener_settings() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::open_notification_listener_settings()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Opens Android's Notification Policy (DND override) settings screen.
#[must_use]
pub fn open_dnd_policy_settings() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::open_dnd_policy_settings()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Opens Android's Battery Optimization settings screen.
#[must_use]
pub fn open_battery_optimization_settings() -> bool {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::open_battery_optimization_settings()
	}
	#[cfg(not(target_os = "android"))]
	{
		false
	}
}

/// Captures structured non-secret contextual metadata JSON from the floating
/// overlay.
#[must_use]
pub fn overlay_capture_context_json() -> String {
	#[cfg(target_os = "android")]
	{
		crate::android::device_bridge::overlay_capture_context_json()
	}
	#[cfg(not(target_os = "android"))]
	{
		String::from("{}")
	}
}

#[cfg(test)]
mod tests {
	use super::{VoiceCallStartError, has_personal_headset, parse_voice_call_start};

	#[test]
	fn parses_structured_voice_call_start_codes() {
		assert_eq!(parse_voice_call_start("ok"), Ok(()));
		assert_eq!(
			parse_voice_call_start("background_locked"),
			Err(VoiceCallStartError::BackgroundLocked)
		);
		assert_eq!(
			parse_voice_call_start("no_mic_permission"),
			Err(VoiceCallStartError::NoMicPermission)
		);
		assert_eq!(parse_voice_call_start("already_active"), Err(VoiceCallStartError::AlreadyActive));
		assert_eq!(
			parse_voice_call_start("audio_unavailable"),
			Err(VoiceCallStartError::AudioUnavailable(String::new()))
		);
		assert_eq!(
			parse_voice_call_start("custom_err"),
			Err(VoiceCallStartError::AudioUnavailable(String::from("custom_err")))
		);
		assert_eq!(VoiceCallStartError::BackgroundLocked.code(), "background_locked");
		assert_eq!(VoiceCallStartError::NoMicPermission.code(), "no_mic_permission");
		assert_eq!(VoiceCallStartError::AlreadyActive.code(), "already_active");
		assert_eq!(VoiceCallStartError::AudioUnavailable(String::new()).code(), "audio_unavailable");
	}

	#[cfg(not(target_os = "android"))]
	#[test]
	fn non_android_personal_headset_stub_is_false() {
		assert!(!has_personal_headset());
	}
}
