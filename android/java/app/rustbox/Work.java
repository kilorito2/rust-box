package app.rustbox;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.provider.MediaStore;
import java.io.IOException;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;

/** What goes on with the app closed. Android decides when. */
public final class Work extends JobService {
    private static final int SEND = 1;
    private static final int NEW_PHOTO = 2;
    private static final int PHOTOS = 3;
    private static final int DAILY = 4;
    private static final String CHANNEL = "transfers";

    private final Map<Integer, AtomicBoolean> stops = new ConcurrentHashMap<>();

    private static JobInfo.Builder job(Context c, int id, int network) {
        return new JobInfo.Builder(id, new ComponentName(c, Work.class)).setRequiredNetworkType(network);
    }

    private static JobScheduler jobs(Context c) {
        return c.getSystemService(JobScheduler.class);
    }

    /** Sends what is waiting. */
    static void send(Context c) {
        JobInfo.Builder job = job(c, SEND, JobInfo.NETWORK_TYPE_ANY).setBackoffCriteria(30_000, JobInfo.BACKOFF_POLICY_EXPONENTIAL);
        if (Build.VERSION.SDK_INT >= 34) {
            // The person asked for it: that way Android doesn't cut it after ten minutes.
            try {
                if (jobs(c).schedule(job.setUserInitiated(true).build()) == JobScheduler.RESULT_SUCCESS) {
                    return;
                }
            } catch (IllegalStateException | SecurityException e) {
                // Only from the screen: as an ordinary one, then.
            }
            job.setUserInitiated(false);
        }
        jobs(c).schedule(job.setPersisted(true).build());
    }

    /** Waits for the next photo, and sends those there are. */
    static void photos(Context c) {
        if (!Photos.isOn()) {
            jobs(c).cancel(NEW_PHOTO);
            jobs(c).cancel(PHOTOS);
            return;
        }
        int flags = JobInfo.TriggerContentUri.FLAG_NOTIFY_FOR_DESCENDANTS;
        jobs(c).schedule(new JobInfo.Builder(NEW_PHOTO, new ComponentName(c, Work.class))
                .addTriggerContentUri(new JobInfo.TriggerContentUri(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, flags))
                .addTriggerContentUri(new JobInfo.TriggerContentUri(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, flags))
                .setTriggerContentUpdateDelay(5_000)
                .setTriggerContentMaxDelay(60_000)
                .build());
        sendPhotos(c);
    }

    private static void sendPhotos(Context c) {
        int network = App.prefs().getBoolean("photosWifi", true) ? JobInfo.NETWORK_TYPE_UNMETERED : JobInfo.NETWORK_TYPE_ANY;
        jobs(c).schedule(job(c, PHOTOS, network).setPersisted(true).setBackoffCriteria(60_000, JobInfo.BACKOFF_POLICY_EXPONENTIAL).build());
    }

    /** Sets going what has to be waiting: it happens every time the app starts, with or without a screen. */
    static void start(Context c) {
        // Brings what is kept up to date, and catches whatever was missed.
        if (jobs(c).getPendingJob(DAILY) == null) {
            jobs(c).schedule(job(c, DAILY, JobInfo.NETWORK_TYPE_UNMETERED).setPersisted(true).setPeriodic(TimeUnit.HOURS.toMillis(6)).build());
        }
        // Android forgets this one when it's turned off.
        if (Photos.isOn() && jobs(c).getPendingJob(NEW_PHOTO) == null) {
            photos(c);
        }
    }

    static void stop(Context c) {
        for (int id : new int[] {SEND, NEW_PHOTO, PHOTOS}) {
            jobs(c).cancel(id);
        }
    }

    @Override
    public boolean onStartJob(JobParameters job) {
        AtomicBoolean stop = new AtomicBoolean();
        int id = job.getJobId();
        stops.put(id, stop);
        if (Build.VERSION.SDK_INT >= 34 && job.isUserInitiatedJob()) {
            setNotification(job, id, notification(), JOB_END_NOTIFICATION_POLICY_REMOVE);
        }
        App.IO.execute(() -> {
            boolean again = false;
            try {
                again = !run(id, stop);
            } catch (IOException | RuntimeException e) {
                again = !stop.get() && id != DAILY;
            }
            App.remember();
            if (!stop.get()) {
                jobFinished(job, again);
            }
            MainActivity.tell("moved");
        });
        return true;
    }

    private boolean run(int id, AtomicBoolean stop) throws IOException {
        if (!Session.exists(this)) {
            return true;
        }
        switch (id) {
            case SEND:
                return Outbox.send(stop::get);
            case NEW_PHOTO:
                photos(this); // it only warns once
                return true;
            case PHOTOS:
                boolean all = Photos.send(this, stop::get);
                if (all) {
                    App.prefs().edit().remove("photosError").apply();
                }
                return all;
            default:
                Outbox.send(stop::get);
                photos(this);
                Engine.ask("refresh");
                return true;
        }
    }

    @Override
    public boolean onStopJob(JobParameters job) {
        AtomicBoolean stop = stops.remove(job.getJobId());
        if (stop != null) {
            stop.set(true);
        }
        return job.getJobId() != DAILY;
    }

    private Notification notification() {
        NotificationChannel channel = new NotificationChannel(CHANNEL, "Transfers", NotificationManager.IMPORTANCE_LOW);
        getSystemService(NotificationManager.class).createNotificationChannel(channel);
        PendingIntent open = PendingIntent.getActivity(this, 0, new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Builder(this, CHANNEL)
                .setSmallIcon(R.drawable.notice)
                .setContentTitle("Sending files to your computer")
                .setProgress(0, 0, true)
                .setContentIntent(open)
                .setOngoing(true)
                .build();
    }
}
