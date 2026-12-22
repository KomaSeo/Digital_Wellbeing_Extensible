package io.github.komaseo.digitalwellbeing

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * Responsibility: Start the app's process (its agent, sync and [Guard]) when the phone starts,
 * and after the app was updated, without waiting for the user to open it.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
            // PhoneApplication has started the phone library; the guard keeps it running.
            Guard.start(context)
            // (Where Android refuses the ordinary start from the background, the foreground one is used.)
        }
    }
}
