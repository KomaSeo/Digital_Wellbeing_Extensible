package io.github.komaseo.digitalwellbeing

import android.app.admin.DeviceAdminReceiver
import android.content.ComponentName
import android.content.Context

/**
 * Responsibility: Be the app's device-owner component. `adb shell dpm set-device-owner
 * io.github.komaseo.digitalwellbeing/.OwnerReceiver` makes the app the phone's device owner, so
 * that [Protection] can keep it from being uninstalled or escaped while strict mode is on.
 */
class OwnerReceiver : DeviceAdminReceiver() {
    companion object {
        fun component(context: Context) = ComponentName(context, OwnerReceiver::class.java)
    }
}
