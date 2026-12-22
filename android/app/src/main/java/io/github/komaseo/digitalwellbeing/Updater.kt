package io.github.komaseo.digitalwellbeing

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.util.Log
import java.io.File
import java.net.HttpURLConnection
import java.net.URL

/**
 * Responsibility: Install the newest app ([APP_DOWNLOAD]) over this one. As device owner Android
 * installs it without asking; otherwise Android shows its own "update this app?" screen.
 * Updates matter because the server stops syncing a phone whose app is older than another
 * device's program, and PCs update themselves.
 */
object Updater {
    private const val TAG = "DigitalWellbeing"

    @Volatile
    var running = false
        private set

    /** Download and install on a background thread; a second call while one runs does nothing. */
    fun install(context: Context) {
        if (running) return
        running = true
        val appContext = context.applicationContext
        Thread {
            try {
                val apk = download(appContext)
                installFile(appContext, apk)
            } catch (error: Exception) {
                Log.e(TAG, "update failed: $error")
                running = false
            }
        }.start()
    }

    /** The APK in the app's cache, following GitHub's redirect to its file host. */
    private fun download(context: Context): File {
        var address = URL(APP_DOWNLOAD)
        repeat(MAX_REDIRECTS) {
            val connection = address.openConnection() as HttpURLConnection
            connection.instanceFollowRedirects = false
            connection.connectTimeout = 20_000
            connection.readTimeout = 60_000
            when (connection.responseCode) {
                in 300..399 -> {
                    address = URL(address, connection.getHeaderField("Location"))
                    connection.disconnect()
                }
                HttpURLConnection.HTTP_OK -> {
                    val file = File(context.cacheDir, "update.apk")
                    connection.inputStream.use { input -> file.outputStream().use { input.copyTo(it) } }
                    return file
                }
                else -> error("download answered ${connection.responseCode}")
            }
        }
        error("too many redirects")
    }

    private fun installFile(context: Context, apk: File) {
        val installer = context.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        params.setAppPackageName(context.packageName)
        val sessionId = installer.createSession(params)
        installer.openSession(sessionId).use { session ->
            apk.inputStream().use { input ->
                session.openWrite("app.apk", 0, apk.length()).use { output ->
                    input.copyTo(output)
                    session.fsync(output)
                }
            }
            val result = PendingIntent.getBroadcast(
                context, sessionId, Intent(context, InstallResult::class.java),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
            )
            session.commit(result.intentSender)
        }
        Log.i(TAG, "update handed to the installer")
    }

    private const val MAX_REDIRECTS = 5

    /** Responsibility: Hear how an update ended; show Android's question when one is needed. */
    class InstallResult : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                @Suppress("DEPRECATION")
                val confirm = intent.getParcelableExtra<Intent>(Intent.EXTRA_INTENT)
                confirm?.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)?.let(context::startActivity)
                return
            }
            Log.i(TAG, "update ended: $status ${intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE)}")
            running = false
        }
    }
}
