package io.github.komaseo.digitalwellbeing

import android.accessibilityservice.AccessibilityService
import android.content.Intent
import android.graphics.Bitmap
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.view.Display
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.inputmethod.InputMethodManager
import org.json.JSONObject
import java.nio.ByteBuffer
import java.util.concurrent.Executors

/**
 * Responsibility: Be the phone's eyes and hands for the app check (the owner: "핸드폰의 앱도 같이
 * 창 검사를 하고"): report the app in front to the phone library (its package, its name, the
 * screen's title and a browser's address), take a screenshot when the AI judges (Android 11+),
 * and do what the library decides: press Home for a blocked app and show why, or bring this app
 * forward while the phone is locked (no task, paused, report due).
 *
 * Android lets no app close another; pressing Home and covering with this app is how the phone
 * blocks. The service keeps the app's process (and so its agent and sync) running.
 */
class ScreenReader : AccessibilityService() {
    private val handler = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor()
    private var lastReport = ""
    private var lastContentReport = 0L
    private var frontPackage = ""
    private var passThrough: Set<String> = emptySet()

    override fun onServiceConnected() {
        super.onServiceConnected()
        running = true
        passThrough = passThroughPackages()
        worker.execute { Native.screen(JSONObject().put("service", true).toString()) }
        handler.post(poll)
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent) {
        when (event.eventType) {
            AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED,
            AccessibilityEvent.TYPE_WINDOWS_CHANGED -> report()
            // A browser's page changes without a new window: look again, at most once a second.
            AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED -> {
                val now = System.currentTimeMillis()
                if (now - lastContentReport > CONTENT_REPORT_MILLIS) {
                    lastContentReport = now
                    report()
                }
            }
        }
    }

    override fun onInterrupt() {}

    override fun onDestroy() {
        running = false
        handler.removeCallbacks(poll)
        worker.execute { Native.screen(JSONObject().put("service", false).toString()) }
        worker.shutdown()
        super.onDestroy()
    }

    /** The app in front, as the library wants it; sent only when it changed. */
    private fun report() {
        val root = rootInActiveWindow ?: return
        val packageName = root.packageName?.toString() ?: return
        frontPackage = packageName
        val (address, pageTitle) = findPage(root)
        // A browser's page title (its web content's name); other apps: the window's title.
        val title = pageTitle.ifEmpty { windows.firstOrNull { it.isActive }?.title?.toString().orEmpty() }
        val label = try {
            packageManager.getApplicationLabel(packageManager.getApplicationInfo(packageName, 0)).toString()
        } catch (error: Exception) {
            packageName
        }
        val report = JSONObject()
            .put("service", true)
            .put("package", packageName)
            .put("label", label)
            .put("title", title)
            .put("address", address)
            // This app, the keyboard, the system's bars and the home screen are never judged.
            .put("ignored", packageName == this.packageName || packageName in passThrough)
            .toString()
        if (report == lastReport) return
        lastReport = report
        worker.execute { Native.screen(report) }
    }

    /**
     * A browser's address bar text (by its view id) and its page's title (the web content's
     * node, a "WebView" in Chrome and its kin); both "" for other apps.
     */
    private fun findPage(root: AccessibilityNodeInfo): Pair<String, String> {
        val queue = ArrayDeque<AccessibilityNodeInfo>()
        queue.add(root)
        var looked = 0
        var address = ""
        var pageTitle = ""
        while (queue.isNotEmpty() && looked < MAX_NODES && (address.isEmpty() || pageTitle.isEmpty())) {
            val node = queue.removeFirst()
            looked++
            val id = node.viewIdResourceName.orEmpty()
            if (address.isEmpty() && ADDRESS_IDS.any { id.endsWith(it) }) {
                address = node.text?.toString().orEmpty().trim()
            }
            if (pageTitle.isEmpty() && node.className?.toString() == "android.webkit.WebView") {
                pageTitle = (node.text ?: node.contentDescription)?.toString().orEmpty().trim()
            }
            for (index in 0 until node.childCount) node.getChild(index)?.let(queue::add)
        }
        // Only a browser (an address bar) has a page; an app's web view is just part of it.
        return if (address.isEmpty()) "" to "" else address to pageTitle
    }

    /** Ask the library what to do, every [POLL_MILLIS], and do it on the main thread. */
    private val poll = object : Runnable {
        override fun run() {
            if (!running) return
            worker.execute {
                val reply = try {
                    JSONObject(Native.screenPoll())
                } catch (error: Throwable) {
                    null
                }
                if (reply != null) handler.post { act(reply) }
            }
            handler.postDelayed(this, POLL_MILLIS)
        }
    }

    private fun act(reply: JSONObject) {
        val actions = reply.optJSONArray("actions")
        for (index in 0 until (actions?.length() ?: 0)) {
            when (actions!!.optString(index)) {
                // A blocked app or page: to the home screen, then this app says why.
                "block" -> {
                    performGlobalAction(GLOBAL_ACTION_HOME)
                    openApp("block")
                }
            }
        }
        // Locked (no task, paused, report due): any other app brings this app back, but calls,
        // the keyboard, the system's bars and the settings stay usable.
        if (reply.optBoolean("cover") && frontPackage.isNotEmpty() &&
            frontPackage != packageName && frontPackage !in passThrough &&
            !frontPackage.startsWith("com.android.settings") && !isCallApp(frontPackage)
        ) {
            openApp("lock")
        }
        if (reply.optBoolean("screenshot_wanted")) takeScreenshotForTheAi()
    }

    private fun openApp(screen: String) {
        startActivity(
            Intent(this, MainActivity::class.java)
                .putExtra(MainActivity.SCREEN, screen)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_REORDER_TO_FRONT),
        )
    }

    /** A screenshot, scaled down, as RGBA for the library (Android 11+; none before). */
    private fun takeScreenshotForTheAi() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            worker.execute { Native.screenshot(ByteArray(0), 0, 0) }
            return
        }
        takeScreenshot(Display.DEFAULT_DISPLAY, worker, object : TakeScreenshotCallback {
            override fun onSuccess(result: ScreenshotResult) {
                val bytes = try {
                    val hardware = Bitmap.wrapHardwareBuffer(result.hardwareBuffer, result.colorSpace)
                    val software = hardware?.copy(Bitmap.Config.ARGB_8888, false)
                    result.hardwareBuffer.close()
                    software?.let(::scaledRgba)
                } catch (error: Throwable) {
                    null
                }
                if (bytes == null) Native.screenshot(ByteArray(0), 0, 0)
                else Native.screenshot(bytes.first, bytes.second, bytes.third)
            }

            override fun onFailure(errorCode: Int) {
                Native.screenshot(ByteArray(0), 0, 0)
            }
        })
    }

    /** The bitmap at most [SCREENSHOT_SIDE] pixels on its long side, as RGBA bytes. */
    private fun scaledRgba(bitmap: Bitmap): Triple<ByteArray, Int, Int> {
        val scale = minOf(1f, SCREENSHOT_SIDE.toFloat() / maxOf(bitmap.width, bitmap.height))
        val width = maxOf(1, (bitmap.width * scale).toInt())
        val height = maxOf(1, (bitmap.height * scale).toInt())
        val scaled = if (scale < 1f) Bitmap.createScaledBitmap(bitmap, width, height, true) else bitmap
        val buffer = ByteBuffer.allocate(width * height * 4)
        // ARGB_8888 lies in memory as R, G, B, A.
        scaled.copyPixelsToBuffer(buffer)
        return Triple(buffer.array(), width, height)
    }

    /** Packages that are never judged nor covered: the system's bars, keyboards, the home screen. */
    private fun passThroughPackages(): Set<String> {
        val packages = mutableSetOf("com.android.systemui", "android")
        val inputMethods = getSystemService(InputMethodManager::class.java)
        inputMethods?.enabledInputMethodList?.forEach { packages.add(it.packageName) }
        val home = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
        packageManager.resolveActivity(home, 0)?.activityInfo?.packageName?.let(packages::add)
        return packages
    }

    companion object {
        /** The service is on (Settings → Accessibility); the page shows it. */
        @Volatile
        var running = false

        const val POLL_MILLIS = 700L
        const val CONTENT_REPORT_MILLIS = 1000L
        const val MAX_NODES = 400
        const val SCREENSHOT_SIDE = 1024

        /** The view ids of browsers' address bars (Chrome, Samsung Internet, Firefox, Edge, …). */
        val ADDRESS_IDS = listOf(
            ":id/url_bar", ":id/location_bar_edit_text", ":id/mozac_browser_toolbar_url_view",
            ":id/url_field", ":id/address_bar_edit_text",
        )

        /** Phone calls stay usable while locked. */
        fun isCallApp(packageName: String) =
            listOf("dialer", "incallui", "telecom", "com.android.phone").any { packageName.contains(it) }

        /** The accessibility settings, where the user turns the app check on. */
        fun settingsIntent() = Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
}
