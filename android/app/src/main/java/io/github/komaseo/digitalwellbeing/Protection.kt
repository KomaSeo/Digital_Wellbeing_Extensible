package io.github.komaseo.digitalwellbeing

import android.app.admin.DevicePolicyManager
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.telecom.TelecomManager
import android.util.Log

/**
 * Responsibility: Apply a [ProtectionPlan] on the phone, as its device owner: the user
 * restrictions and the block on uninstalling this app while strict mode is on, and the apps that
 * may run while the phone is locked to this app (lock task). Does nothing when the app is not the
 * device owner.
 */
object Protection {
    private const val TAG = "DigitalWellbeing"

    /** The plan applied last (null before the first), so nothing is set twice. */
    @Volatile
    private var applied: ProtectionPlan? = null

    fun policies(context: Context): DevicePolicyManager =
        context.getSystemService(DevicePolicyManager::class.java)

    /** Whether this app is the phone's device owner. */
    fun isOwner(context: Context): Boolean = policies(context).isDeviceOwnerApp(context.packageName)

    /** Put `plan` in force (only what changed since the last call). */
    fun apply(context: Context, plan: ProtectionPlan) {
        if (!isOwner(context) || plan == applied) return
        val policies = policies(context)
        val owner = OwnerReceiver.component(context)
        try {
            // A debug build (never the released app) keeps USB debugging, so a test phone can
            // still be reached with adb to check the other restrictions and lift them.
            val debugBuild = (context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
            for (restriction in ProtectionPlan.RESTRICTIONS) {
                val keep = debugBuild && restriction == "no_debugging_features"
                if (plan.restrict && !keep) policies.addUserRestriction(owner, restriction)
                else policies.clearUserRestriction(owner, restriction)
            }
            policies.setUninstallBlocked(owner, context.packageName, plan.restrict)
            // While locked to this app: the settings (to turn the app check on again) and calls.
            policies.setLockTaskPackages(owner, lockTaskPackages(context).toTypedArray())
            applied = plan
            Log.i(TAG, "protection: $plan")
        } catch (error: Exception) {
            Log.e(TAG, "protection could not be applied: $error")
        }
    }

    /** The apps that may run while the phone is locked to this app. */
    private fun lockTaskPackages(context: Context): List<String> {
        val packages = mutableListOf(context.packageName, "com.android.settings")
        context.getSystemService(TelecomManager::class.java)?.defaultDialerPackage?.let(packages::add)
        return packages.distinct()
    }

    /**
     * Stop being the device owner (only outside strict mode): every restriction is lifted first,
     * so nothing stays behind that the user could not undo.
     */
    fun release(context: Context): Boolean {
        if (!isOwner(context)) return true
        apply(context, ProtectionPlan(restrict = false, lockToApp = false))
        return try {
            @Suppress("DEPRECATION")
            policies(context).clearDeviceOwnerApp(context.packageName)
            applied = null
            true
        } catch (error: Exception) {
            Log.e(TAG, "could not stop being the device owner: $error")
            false
        }
    }

    /** The command that makes this app the device owner (run once from a PC with adb). */
    fun setupCommand(context: Context) =
        "adb shell dpm set-device-owner ${context.packageName}/.OwnerReceiver"

    /** An intent that opens this app (for the guard to bring it forward). */
    fun openApp(context: Context, screen: String) = Intent(context, MainActivity::class.java)
        .putExtra(MainActivity.SCREEN, screen)
        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_REORDER_TO_FRONT)
}
