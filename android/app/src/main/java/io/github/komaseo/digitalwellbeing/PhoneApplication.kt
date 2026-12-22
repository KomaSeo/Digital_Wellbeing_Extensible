package io.github.komaseo.digitalwellbeing

import android.app.Application
import android.os.Build
import android.util.Log
import java.io.File

/**
 * Responsibility: Start the phone library as soon as the app's process starts: its files in the
 * app's private folder, its sync and (once logged in) its agent keep running while the process
 * lives.
 */
class PhoneApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        val dataDirectory = File(filesDir, "data")
        // A library that cannot load (or start) must not take the app down: the page shows why.
        startProblem = try {
            Native.start(dataDirectory.absolutePath, PhoneName.from(Build.MODEL ?: ""))
        } catch (error: Throwable) {
            error.toString()
        }
        if (startProblem.isNotEmpty()) Log.e("DigitalWellbeing", "the phone library did not start: $startProblem")
        // Keeps the protection in step with strict mode, and the process (agent, sync) alive.
        else Guard.start(this)
    }

    companion object {
        /** Why the phone library did not start ("" when it did). */
        @Volatile
        var startProblem: String = ""
    }
}
