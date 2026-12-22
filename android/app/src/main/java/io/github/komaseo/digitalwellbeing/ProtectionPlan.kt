package io.github.komaseo.digitalwellbeing

/**
 * Responsibility: Decide what the phone protects (the owner: "기기 관리자 권한을 취득 해서 삭제가
 * 안되도록"), from whether the app is the device owner, whether strict mode is on and whether
 * the app check (the accessibility service) is on. Plain JVM code, tested off Android.
 *
 * - [restrict]: no uninstalling this app, no safe mode, no factory reset from the settings, no
 *   developer options or USB debugging, no force-stopping or clearing apps, no new users or work
 *   profiles, no changing the date and time. Only while strict mode is on; all lifted when it ends.
 * - [lockToApp]: the app check was turned off in strict mode: only this app (with the settings, to
 *   turn it on again, and phone calls) may be used until it is on again.
 */
data class ProtectionPlan(val restrict: Boolean, val lockToApp: Boolean) {
    companion object {
        fun of(owner: Boolean, strict: Boolean, screenReaderOn: Boolean) = ProtectionPlan(
            restrict = owner && strict,
            lockToApp = owner && strict && !screenReaderOn,
        )

        /** The user restrictions [restrict] sets (`UserManager.DISALLOW_…` values). */
        val RESTRICTIONS = listOf(
            "no_safe_boot",
            "no_factory_reset",
            "no_debugging_features",
            "no_control_apps",
            "no_add_user",
            "no_add_managed_profile",
            "no_config_date_time",
        )
    }
}
