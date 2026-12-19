package io.github.komaseo.digitalwellbeing

import org.junit.Assert.assertEquals
import org.junit.Test

class PhoneNameTest {
    @Test
    fun theModelBecomesAPlainName() {
        assertEquals("phone-SM-S918N", PhoneName.from("SM-S918N"))
        assertEquals("phone-Pixel-8-Pro", PhoneName.from(" Pixel 8 Pro "))
        assertEquals("phone", PhoneName.from(""))
        assertEquals("phone", PhoneName.from("!!!"))
    }
}
