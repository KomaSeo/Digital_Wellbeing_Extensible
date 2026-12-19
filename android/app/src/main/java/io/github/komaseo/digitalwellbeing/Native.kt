package io.github.komaseo.digitalwellbeing

/**
 * Responsibility: Reach the phone library (`libdigital_wellbeing_phone.so`, built from
 * `apps/phone`): the same agent, planner and sync as a PC's, running in this app's process.
 */
object Native {
    init {
        System.loadLibrary("digital_wellbeing_phone")
    }

    /** Start the library once (its files in [dataDirectory]); "" when it started, else why not. */
    external fun start(dataDirectory: String, phoneName: String): String

    /**
     * One call of the agent's user API or the phone's own (`phone_…`), as JSON text:
     * `{"result": …}` or `{"error": "…"}`. It may wait for the AI: never on the main thread.
     */
    external fun call(method: String, params: String): String

    /**
     * What the app check sees (JSON: `service`, and the app in front: `package`, `label`,
     * `title`, `address`, `ignored`). Called by [ScreenReader] when it changes.
     */
    external fun screen(report: String): String

    /** What [ScreenReader] should do now: `{ "actions": [...], "cover": bool, "screenshot_wanted": bool }`. */
    external fun screenPoll(): String

    /** The screenshot asked for (RGBA, `width` × `height`); empty when it could not be taken. */
    external fun screenshot(rgba: ByteArray, width: Int, height: Int)
}
