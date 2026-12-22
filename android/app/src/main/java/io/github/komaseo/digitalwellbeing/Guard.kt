package io.github.komaseo.digitalwellbeing

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import org.json.JSONObject
import java.util.concurrent.Executors

/**
 * Responsibility: Keep the phone's protection in step with strict mode, always (a foreground
 * service, started with the app and at boot): every [CHECK_MILLIS] it reads strict mode from the
 * phone library and whether the app check is on, applies the [ProtectionPlan] as device owner,
 * brings this app forward when the phone must be locked to it, and updates the app by itself
 * when it is too old to sync (as device owner, no question is asked).
 */
class Guard : Service() {
    private val handler = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor()
    private var lastUpdateTry = 0L

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.guard_channel), NotificationManager.IMPORTANCE_LOW),
        )
        val notification = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(getString(R.string.guard_text))
            .setOngoing(true)
            .setContentIntent(
                android.app.PendingIntent.getActivity(
                    this, 0, Intent(this, MainActivity::class.java),
                    android.app.PendingIntent.FLAG_IMMUTABLE,
                ),
            )
            .build()
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
        handler.post(check)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int) = START_STICKY

    override fun onDestroy() {
        handler.removeCallbacks(check)
        worker.shutdown()
        super.onDestroy()
    }

    private val check = object : Runnable {
        override fun run() {
            worker.execute { checkOnce() }
            handler.postDelayed(this, CHECK_MILLIS)
        }
    }

    private fun checkOnce() {
        val state = try {
            JSONObject(Native.call("phone_state", "{}")).optJSONObject("result")
        } catch (error: Throwable) {
            null
        } ?: return
        val owner = Protection.isOwner(this)
        val plan = ProtectionPlan.of(owner, state.optBoolean("strict"), ScreenReader.running)
        Protection.apply(this, plan)
        lockToApp = plan.lockToApp
        // Once locked (lock task), only the allowed apps run: the settings stay usable to turn the
        // app check on again, so the app is brought forward only before the lock is in place.
        val locked = getSystemService(android.app.ActivityManager::class.java).lockTaskModeState !=
            android.app.ActivityManager.LOCK_TASK_MODE_NONE
        if (plan.lockToApp && !locked && !MainActivity.inFront) {
            handler.post { startActivity(Protection.openApp(this, "relock")) }
        }
        // Too old to sync (another device runs a newer version): as device owner, update now
        // (at most once an hour).
        val now = System.currentTimeMillis()
        if (owner && state.optBoolean("behind") && now - lastUpdateTry > UPDATE_EVERY_MILLIS) {
            lastUpdateTry = now
            Updater.install(this)
        }
    }

    companion object {
        const val CHANNEL = "guard"
        const val NOTIFICATION_ID = 1
        const val CHECK_MILLIS = 5_000L
        const val UPDATE_EVERY_MILLIS = 60 * 60 * 1000L

        /** The phone must be locked to this app now ([ProtectionPlan.lockToApp]). */
        @Volatile
        var lockToApp = false

        /**
         * Start the guard. While the app may start services (it is in front), as an ordinary
         * service: `startForegroundService` gives a deadline of a few seconds to show the
         * notification, and Android ends the whole app when a busy phone misses it. From the
         * background (boot), Android allows only the foreground start.
         */
        fun start(context: Context) {
            val intent = Intent(context, Guard::class.java)
            try {
                context.startService(intent)
            } catch (notAllowed: IllegalStateException) {
                try {
                    context.startForegroundService(intent)
                } catch (error: Exception) {
                    Log.e("DigitalWellbeing", "the guard did not start: $error")
                }
            } catch (error: Exception) {
                Log.e("DigitalWellbeing", "the guard did not start: $error")
            }
        }
    }
}
