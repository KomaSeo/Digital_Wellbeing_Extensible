package io.github.komaseo.digitalwellbeing

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ProtectionPlanTest {
    @Test
    fun onlyADeviceOwnerInStrictModeProtects() {
        assertEquals(ProtectionPlan(restrict = false, lockToApp = false), ProtectionPlan.of(owner = false, strict = true, screenReaderOn = false))
        assertEquals(ProtectionPlan(restrict = false, lockToApp = false), ProtectionPlan.of(owner = true, strict = false, screenReaderOn = false))
        assertEquals(ProtectionPlan(restrict = true, lockToApp = false), ProtectionPlan.of(owner = true, strict = true, screenReaderOn = true))
        // The app check turned off in strict mode: only this app until it is on again.
        assertEquals(ProtectionPlan(restrict = true, lockToApp = true), ProtectionPlan.of(owner = true, strict = true, screenReaderOn = false))
    }

    @Test
    fun theRestrictionsAreAndroidsNames() {
        assertTrue("no_safe_boot" in ProtectionPlan.RESTRICTIONS)
        assertTrue("no_control_apps" in ProtectionPlan.RESTRICTIONS)
        assertEquals(ProtectionPlan.RESTRICTIONS.size, ProtectionPlan.RESTRICTIONS.toSet().size)
    }
}
