package io.github.komaseo.digitalwellbeing

/**
 * Responsibility: Name this phone for the sync server (its device id comes from the name) from
 * the phone's model, e.g. "SM-S918N" → "phone-SM-S918N". Plain JVM code, tested off Android.
 */
object PhoneName {
    fun from(model: String): String {
        val cleaned = model.trim().map { character ->
            if (character.isLetterOrDigit() || character == '-') character else '-'
        }.joinToString("").trim('-')
        return if (cleaned.isEmpty()) "phone" else "phone-" + cleaned.take(30)
    }
}
