package so.stencil.platform;

import android.app.job.JobParameters;
import android.app.job.JobService;

/**
 * Network-constrained {@link JobService} that wakes up after connectivity
 * returns (surviving OEM background freeze) and flushes any pending encrypted
 * {@link OutboxStore} handoffs once the device is unlocked.
 */
public final class OutboxFlushJobService extends JobService {
    @Override
    public boolean onStartJob(final JobParameters params) {
        new Thread(() -> {
            boolean needsReschedule = false;
            try {
                needsReschedule = OutboxStore.flushFromJob(getApplicationContext());
            } finally {
                jobFinished(params, needsReschedule);
            }
        }, "stencil-outbox-job").start();
        return true;
    }

    @Override
    public boolean onStopJob(JobParameters params) {
        return !OutboxStore.pendingSummary(getApplicationContext()).isEmpty();
    }
}
