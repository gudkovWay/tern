package so.stencil.platform;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import java.util.Arrays;
import org.json.JSONObject;

/** One explicit, in-process call. Neither a redelivered intent nor a notification
 * action is authority to acquire a microphone. No connection to the lock UI. */
public final class CarlyCallService extends Service {
    private static final String CHANNEL = "tern.carly.call";
    private static final int ID = 0x43414c4c;
    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static Call current;

    private static final class Call {
        final long epoch = SystemClock.elapsedRealtimeNanos();
        final CarlyCallSegments segments = new CarlyCallSegments();
        volatile boolean active = true;
        volatile boolean muted, silenced;
        volatile String error;
        private long revision;
        CarlyCallService service;
        volatile CarlyCallAudio output;
        PowerManager.WakeLock cpu;
        boolean workerRunning;

        synchronized String status() {
            return "{\"epoch\":" + epoch + ",\"active\":" + active + ",\"muted\":" + muted
                    + ",\"silenced\":" + silenced + ",\"level\":" + segments.level
                    + ",\"revision\":" + revision + ",\"talking\":" + segments.talking()
                    + ",\"selection\":" + segments.nextSelection()
                    + ",\"captured_ms\":" + segments.capturedMs
                    + ",\"headset\":" + (active && output != null && output.headset())
                    + ",\"speaking\":" + (active && output != null && output.speaking)
                    + ",\"error\":" + (error == null ? "null" : JSONObject.quote(error)) + "}";
        }

        synchronized void mute(boolean on) {
            if (!active || muted == on) return;
            revision++;
            muted = on;
            silenced = false;
            segments.clear();
            if (output != null) output.silence();
            notifyAll();
            MAIN.post(() -> {
                if (active && service != null) service.update(this);
            });
            StencilActivity.nativeCarlyCallWake();
        }

        synchronized void end(String reason) {
            if (!active) return;
            active = false;
            error = reason;
            segments.clear();
            if (output != null) output.silence();
            notifyAll();
            StencilActivity.nativeCarlyCallWake();
            MAIN.post(() -> {
                if (service != null) service.finishCall(this);
                else if (!workerRunning) VoiceRecorder.releaseCall(epoch);
            });
        }

        void capture() {
            AudioRecord mic = null;
            byte[] frame = new byte[CarlyCallSegments.FRAME];
            try {
                int min = AudioRecord.getMinBufferSize(16000, AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT);
                if (min <= 0) throw new IllegalStateException();
                mic = new AudioRecord(MediaRecorder.AudioSource.VOICE_COMMUNICATION, 16000,
                        AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT,
                        Math.max(min * 2, frame.length * 10));
                int tick = 0;
                long reading = -1;
                while (active) {
                    synchronized (this) {
                        if (reading != revision) {
                            if (reading != -1) mic.stop();
                            Arrays.fill(frame, (byte) 0);
                            while (active && muted) wait();
                            if (!active) break;
                            mic.startRecording();
                            if (mic.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
                                throw new IllegalStateException();
                            }
                            reading = revision;
                            tick = 0;
                        }
                    }
                    for (int offset = 0; offset < frame.length;) {
                        int n = mic.read(frame, offset, frame.length - offset);
                        if (n <= 0) throw new IllegalStateException();
                        offset += n;
                    }
                    boolean poll = tick++ % 5 == 0;
                    boolean blocked = poll && VoiceRecorder.isSilenced(mic);
                    synchronized (this) {
                        if (!active || reading != revision) continue;
                        if (poll && blocked != silenced) {
                            silenced = blocked;
                            reading = ++revision;
                            segments.clear();
                            if (blocked) output.silence();
                            MAIN.post(() -> { if (active && service != null) service.update(this); });
                        }
                        if (silenced) {
                            if (poll) StencilActivity.nativeCarlyCallWake();
                            continue;
                        }
                        boolean talking = segments.talking();
                        boolean onset = segments.accept(frame);
                        if (onset) output.silence();
                        if (segments.overflow) {
                            end("Распознавание не успевает за речью");
                            break;
                        }
                        if (poll || onset || talking != segments.talking()) {
                            StencilActivity.nativeCarlyCallWake();
                        }
                    }
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                end("Запись прервана");
            } catch (RuntimeException e) {
                end("Микрофон недоступен");
            } finally {
                Arrays.fill(frame, (byte) 0);
                if (mic != null) {
                    try { mic.release(); } catch (RuntimeException disconnected) {}
                }
                MAIN.post(() -> {
                    workerRunning = false;
                    if (service == null) VoiceRecorder.releaseCall(epoch);
                });
            }
        }
    }

    static synchronized String begin(Context context) {
        if (current != null && current.active) return "Звонок уже идёт";
        Call call = new Call();
        if (!VoiceRecorder.reserveCall(call.epoch)) return "Микрофон занят";
        current = call;
        try {
            Intent start = new Intent(context, CarlyCallService.class)
                    .setAction("start").putExtra("epoch", call.epoch);
            if (context.startForegroundService(start) != null) return "ok";
        } catch (RuntimeException denied) {
            // System foreground/while-in-use restrictions always win.
        }
        call.end("Не удалось запустить звонок");
        return call.error;
    }

    static synchronized String status() {
        return current == null ? null : current.status();
    }

    static synchronized byte[] takePcm() {
        if (current == null) return null;
        synchronized (current) {
            return current.active && !current.muted && !current.silenced
                    ? current.segments.take() : null;
        }
    }

    static synchronized void control(Context context, String action, int value, String text) {
        if ("quiet".equals(action)) {
            StencilNotifications.routeAgentAlerts(value != 0);
            return;
        }
        Call call = current;
        if (call == null || !call.active) {
            if ("cue".equals(action)) CarlyCallAudio.alert(context.getApplicationContext());
            return;
        }
        synchronized (call) {
            if (!call.active) return;
            if ("end".equals(action)) call.end(null);
            else if ("mute".equals(action)) call.mute(value != 0);
            else if ("selection".equals(action)) call.segments.selection = Long.parseLong(text);
            else if (call.output != null) {
                if ("silence".equals(action)) call.output.silence();
                else if ("volume".equals(action)) call.output.volume(value);
                else if (!call.muted && !call.silenced && !call.segments.talking()) {
                    if ("speak".equals(action)) call.output.speak(text);
                    if ("cue".equals(action)) call.output.cue();
                }
            }
        }
    }

    private Call bound;

    @Override public IBinder onBind(Intent intent) { return null; }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        Call call;
        synchronized (CarlyCallService.class) { call = current; }
        if (call == null || !call.active || intent == null
                || intent.getLongExtra("epoch", 0) != call.epoch) {
            if (bound == null && (call == null || !call.active)) stopSelfResult(startId);
            return START_NOT_STICKY;
        }
        String action = intent.getAction();
        if ("end".equals(action)) call.end(null);
        else if ("mute".equals(action)) call.mute(true);
        else if ("resume".equals(action)) call.mute(false);
        else if ("start".equals(action) && call.service == null) {
            bound = call;
            call.service = this;
            try {
                NotificationChannel channel = new NotificationChannel(CHANNEL, "Звонок Carly",
                        NotificationManager.IMPORTANCE_LOW);
                channel.setSound(null, null);
                getSystemService(NotificationManager.class).createNotificationChannel(channel);
                Notification notification = notification(call);
                if (Build.VERSION.SDK_INT >= 30) {
                    startForeground(ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
                } else startForeground(ID, notification);
                call.cpu = getSystemService(PowerManager.class).newWakeLock(
                        PowerManager.PARTIAL_WAKE_LOCK, "Tern:CarlyCall");
                call.cpu.acquire();
                call.output = new CarlyCallAudio(this, call::end, message -> {
                    if (call.active) {
                        call.error = message;
                        StencilActivity.nativeCarlyCallWake();
                    }
                });
                call.output.open();
                if (call.active) {
                    new Thread(call::capture, "tern-carly-call").start();
                    call.workerRunning = true;
                }
            } catch (RuntimeException error) {
                call.end("Не удалось открыть аудиоканал");
            }
        }
        return START_NOT_STICKY;
    }

    private Notification.Action action(Call call, String action, String label) {
        Intent intent = new Intent(this, CarlyCallService.class).setAction(action)
                .setData(android.net.Uri.parse("tern-call:" + call.epoch)).putExtra("epoch", call.epoch);
        PendingIntent pending = PendingIntent.getService(this, 0, intent, PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Action.Builder(null, label, pending).build();
    }

    private Notification notification(Call call) {
        Notification.Builder b = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(R.drawable.ic_notification).setOngoing(true).setOnlyAlertOnce(true)
                .setVisibility(Notification.VISIBILITY_PUBLIC).setContentTitle("Carly · Звонок")
                .setContentText(call.muted ? "Микрофон выключен" : call.silenced
                        ? "Микрофон недоступен" : "Микрофон включён")
                .addAction(call.muted ? action(call, "resume", "Включить микрофон")
                        : action(call, "mute", "Заглушить"))
                .addAction(action(call, "end", "Отбой"));
        if (Build.VERSION.SDK_INT >= 31) {
            b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        return b.build();
    }

    private void update(Call call) {
        getSystemService(NotificationManager.class).notify(ID, notification(call));
    }

    private void finishCall(Call call) {
        if (bound != call) return;
        bound = null;
        call.service = null;
        if (call.output != null) call.output.close();
        call.output = null;
        if (call.cpu != null && call.cpu.isHeld()) call.cpu.release();
        if (!call.workerRunning) VoiceRecorder.releaseCall(call.epoch);
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
    }

    @Override public void onDestroy() {
        if (bound != null) {
            bound.end(null);
            finishCall(bound);
        }
        super.onDestroy();
    }
}
