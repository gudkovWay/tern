package so.stencil.platform;

import android.content.Context;
import android.media.AudioDeviceCallback;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;

/**
 * Lightweight, battery-safe pre-call personal headset detector.
 *
 * Tracks connected personal audio outputs (Bluetooth A2DP/SCO/BLE headset, wired
 * headset/headphones, USB headset) via {@link AudioManager#getDevices(int)} and
 * {@link AudioDeviceCallback} without acquiring audio focus, changing audio mode,
 * starting Bluetooth SCO, or opening a microphone/playback stream.
 *
 * Used strictly as a pre-call availability signal (e.g. before offering a proactive
 * voice briefing on Even G2). Active-call privacy enforcement remains solely in
 * {@link CarlyCallAudio}.
 */
final class PersonalHeadsetMonitor {
    /** Safety refresh window so an OS/OEM background freeze can never leave stale cache. */
    static final long CACHE_TTL_MS = 2000L;

    private AudioManager manager;
    private AudioDeviceCallback callback;
    private boolean attached;
    private boolean callbackRegistered;
    private volatile boolean connected;
    private volatile long lastRefreshMs;

    /**
     * Classifies an {@link AudioDeviceInfo} output type as a personal headset/earphone
     * route for pre-call availability detection.
     *
     * Explicitly excludes built-in speaker/earpiece, hearing-aid-only outputs,
     * BLE speakers/broadcasts, HDMI/line/USB generic devices, and unknown sinks.
     */
    static boolean isPersonalHeadsetType(int type, int sdkInt) {
        switch (type) {
            case AudioDeviceInfo.TYPE_BLUETOOTH_A2DP:
            case AudioDeviceInfo.TYPE_BLUETOOTH_SCO:
            case AudioDeviceInfo.TYPE_WIRED_HEADSET:
            case AudioDeviceInfo.TYPE_WIRED_HEADPHONES:
                return true;
            case AudioDeviceInfo.TYPE_USB_HEADSET:
                return sdkInt == 0 || sdkInt >= 26;
            case AudioDeviceInfo.TYPE_BLE_HEADSET:
                return sdkInt == 0 || sdkInt >= 31;
            default:
                return false;
        }
    }

    static boolean isPersonalHeadsetType(int type) {
        return isPersonalHeadsetType(type, Build.VERSION.SDK_INT);
    }

    /** Pure type-array helper for host-JVM unit tests. */
    static boolean hasPersonalHeadsetInTypes(int[] outputTypes, int sdkInt) {
        if (outputTypes == null) return false;
        for (int type : outputTypes) {
            if (isPersonalHeadsetType(type, sdkInt)) {
                return true;
            }
        }
        return false;
    }

    static boolean hasPersonalHeadsetInTypes(int[] outputTypes) {
        return hasPersonalHeadsetInTypes(outputTypes, Build.VERSION.SDK_INT);
    }

    static boolean hasPersonalHeadsetInDevices(AudioDeviceInfo[] devices) {
        if (devices == null) return false;
        for (AudioDeviceInfo dev : devices) {
            if (dev != null && dev.isSink() && isPersonalHeadsetType(dev.getType())) {
                return true;
            }
        }
        return false;
    }

    /** Direct stateless check against {@link AudioManager#GET_DEVICES_OUTPUTS}. */
    static boolean queryDirect(Context context) {
        if (context == null) return false;
        try {
            Context appCtx = context.getApplicationContext();
            Context target = appCtx != null ? appCtx : context;
            AudioManager am = target.getSystemService(AudioManager.class);
            return queryManager(am);
        } catch (RuntimeException ignored) {
            return false;
        }
    }

    private static boolean queryManager(AudioManager am) {
        if (am == null) return false;
        try {
            return hasPersonalHeadsetInDevices(am.getDevices(AudioManager.GET_DEVICES_OUTPUTS));
        } catch (RuntimeException ignored) {
            return false;
        }
    }

    /**
     * Attaches an {@link AudioDeviceCallback} using the application context so the
     * activity instance is never retained. Idempotent across repeated calls.
     */
    synchronized void attach(Context context) {
        if (attached) {
            if (manager != null) {
                connected = queryManager(manager);
                lastRefreshMs = safeElapsedMs();
            }
            return;
        }
        if (context == null) return;
        AudioManager am;
        try {
            Context appCtx = context.getApplicationContext();
            Context target = appCtx != null ? appCtx : context;
            am = target.getSystemService(AudioManager.class);
        } catch (RuntimeException ignored) {
            am = null;
        }
        if (am == null) {
            connected = false;
            lastRefreshMs = 0L;
            return;
        }
        final AudioManager boundManager = am;
        AudioDeviceCallback cb = new AudioDeviceCallback() {
            @Override
            public void onAudioDevicesAdded(AudioDeviceInfo[] addedDevices) {
                refreshFromCallback(boundManager);
            }

            @Override
            public void onAudioDevicesRemoved(AudioDeviceInfo[] removedDevices) {
                refreshFromCallback(boundManager);
            }
        };
        manager = am;
        callback = cb;
        attached = true;
        callbackRegistered = false;
        try {
            am.registerAudioDeviceCallback(cb, new Handler(Looper.getMainLooper()));
            callbackRegistered = true;
        } catch (RuntimeException ignored) {
            callback = null;
        }
        connected = queryManager(am);
        lastRefreshMs = safeElapsedMs();
    }

    /** Unregisters the {@link AudioDeviceCallback} and clears all references. Idempotent. */
    synchronized void detach() {
        if (!attached) return;
        AudioManager am = manager;
        AudioDeviceCallback cb = callback;
        boolean registered = callbackRegistered;
        attached = false;
        callbackRegistered = false;
        manager = null;
        callback = null;
        connected = false;
        lastRefreshMs = 0L;
        if (registered && am != null && cb != null) {
            try {
                am.unregisterAudioDeviceCallback(cb);
            } catch (RuntimeException ignored) {
            }
        }
    }

    /**
     * Returns whether a personal headset/headphones output is currently connected.
     * Uses the live {@link AudioDeviceCallback} cache while attached, with a bounded
     * safety refresh window and stateless fallback if detached.
     */
    boolean hasPersonalHeadset(Context context) {
        AudioManager am;
        boolean useCache;
        synchronized (this) {
            am = manager;
            useCache = attached && callbackRegistered && am != null;
        }
        if (useCache) {
            long now = safeElapsedMs();
            long age = now - lastRefreshMs;
            if (lastRefreshMs > 0L && age >= 0L && age < CACHE_TTL_MS) {
                return connected;
            }
            boolean fresh = queryManager(am);
            connected = fresh;
            lastRefreshMs = now;
            return fresh;
        }
        return queryDirect(context);
    }

    private void refreshFromCallback(AudioManager expectedManager) {
        boolean changed;
        synchronized (this) {
            if (!attached || manager != expectedManager) return;
            boolean prev = connected;
            boolean now = queryManager(expectedManager);
            connected = now;
            lastRefreshMs = safeElapsedMs();
            changed = (prev != now);
        }
        if (changed) {
            StencilActivity.wakeCarlyCall();
        }
    }

    private static long safeElapsedMs() {
        try {
            return SystemClock.elapsedRealtime();
        } catch (RuntimeException ignored) {
            return 0L;
        }
    }
}
