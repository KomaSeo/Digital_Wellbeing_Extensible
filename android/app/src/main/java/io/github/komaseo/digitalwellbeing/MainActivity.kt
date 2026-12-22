package io.github.komaseo.digitalwellbeing

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.webkit.JavascriptInterface
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.window.OnBackInvokedDispatcher
import org.json.JSONObject
import java.util.concurrent.Executors

/**
 * Responsibility: Show the phone's page (assets/phone.html: the Work and To-do tabs and the
 * login) and carry its calls to the phone library ([Native]), which runs this phone's own agent
 * (the owner: "핸드폰에서도 할일, 일하기 탭의 모든 기능을 사용할 수 있게"). Nothing else is loaded.
 */
class MainActivity : Activity() {
    private lateinit var webView: WebView
    private val requests = Executors.newCachedThreadPool()

    companion object {
        /** The extra that says which screen [ScreenReader] or [Guard] opened the app for. */
        const val SCREEN = "screen"

        /** This app is on the screen (the guard brings it back when it must). */
        @Volatile
        var inFront = false
    }

    private val lockHandler = android.os.Handler(android.os.Looper.getMainLooper())

    /** Enter or leave lock task as the guard says ([ProtectionPlan.lockToApp]), every second. */
    private val lockCheck = object : Runnable {
        override fun run() {
            val activities = getSystemService(android.app.ActivityManager::class.java)
            val locked = activities.lockTaskModeState != android.app.ActivityManager.LOCK_TASK_MODE_NONE
            val policies = Protection.policies(this@MainActivity)
            try {
                if (Guard.lockToApp && !locked && policies.isLockTaskPermitted(packageName)) startLockTask()
                if (!Guard.lockToApp && locked) stopLockTask()
            } catch (error: Exception) {
                android.util.Log.e("DigitalWellbeing", "lock task: $error")
            }
            lockHandler.postDelayed(this, 1000)
        }
    }

    /** The screen the app was opened for by [ScreenReader] ("block", "lock"), until the page takes it. */
    @Volatile
    private var pendingScreen = ""

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        pendingScreen = intent?.getStringExtra(SCREEN).orEmpty()
        showPage()
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                OnBackInvokedDispatcher.PRIORITY_DEFAULT,
            ) { goBack() }
        }
    }

    /** A new WebView with the page; also after the WebView's renderer died. */
    @SuppressLint("SetJavaScriptEnabled")
    private fun showPage() {
        webView = WebView(this)
        webView.settings.javaScriptEnabled = true
        webView.settings.allowFileAccess = false
        webView.settings.allowContentAccess = false
        // The page asks with confirm() before some actions.
        webView.webChromeClient = WebChromeClient()
        webView.webViewClient = object : WebViewClient() {
            // The page never leaves itself.
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) = true

            // The renderer process died (low memory): start the page again instead of letting
            // the whole app go down with it. The agent keeps running in this process.
            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                if (view === webView) {
                    (view.parent as? android.view.ViewGroup)?.removeView(view)
                    view.destroy()
                    if (!isDestroyed) showPage()
                }
                return true
            }
        }
        webView.addJavascriptInterface(Bridge(), "DigitalWellbeing")
        setContentView(webView)
        webView.loadUrl("file:///android_asset/phone.html")
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        pendingScreen = intent.getStringExtra(SCREEN).orEmpty()
        if (pendingScreen.isNotEmpty()) webView.evaluateJavascript("window.phoneResume && window.phoneResume()", null)
    }

    @Deprecated("Android 13 and newer use the back callback registered in onCreate")
    override fun onBackPressed() {
        goBack()
    }

    /** Back closes a form or an opened to-do first, then the app. */
    private fun goBack() {
        webView.evaluateJavascript("window.phoneBack ? window.phoneBack() : false") { handled ->
            if (handled != "true") finish()
        }
    }

    override fun onResume() {
        super.onResume()
        inFront = true
        lockHandler.post(lockCheck)
        webView.onResume()
        webView.resumeTimers()
        webView.evaluateJavascript("window.phoneResume && window.phoneResume()", null)
    }

    override fun onPause() {
        inFront = false
        lockHandler.removeCallbacks(lockCheck)
        // No polling while the app is not on the screen.
        webView.onPause()
        webView.pauseTimers()
        super.onPause()
    }

    override fun onDestroy() {
        requests.shutdownNow()
        webView.destroy()
        super.onDestroy()
    }

    /** What the page may call, as `DigitalWellbeing.…` (only the bundled page is ever loaded). */
    inner class Bridge {
        private val preferences = getSharedPreferences("phone", Context.MODE_PRIVATE)

        /** A value the page keeps between starts ("" when there is none), e.g. the open tab. */
        @JavascriptInterface
        fun get(key: String): String = preferences.getString(key, "") ?: ""

        /** Keep a value; "" removes it. */
        @JavascriptInterface
        fun set(key: String, value: String) {
            preferences.edit().apply { if (value.isEmpty()) remove(key) else putString(key, value) }.apply()
        }

        @JavascriptInterface
        fun version(): String = packageManager.getPackageInfo(packageName, 0).versionName ?: ""

        /** Whether the app check (the accessibility service) is on. */
        @JavascriptInterface
        fun screenReaderOn(): Boolean = ScreenReader.running

        /** Open the accessibility settings, where the user turns the app check on. */
        @JavascriptInterface
        fun openScreenReaderSettings() {
            runOnUiThread { startActivity(ScreenReader.settingsIntent()) }
        }

        /**
         * The phone's protection: `owner` (device owner), `lockToApp`, `updating`, and the adb
         * command that makes the app the device owner.
         */
        @JavascriptInterface
        fun protection(): String = JSONObject()
            .put("owner", Protection.isOwner(this@MainActivity))
            .put("lockToApp", Guard.lockToApp)
            .put("updating", Updater.running)
            .put("setup", Protection.setupCommand(this@MainActivity))
            .toString()

        /** Stop being the device owner (the page offers it only outside strict mode). */
        @JavascriptInterface
        fun releaseOwner(): Boolean = Protection.release(this@MainActivity)

        /** Install the newest app: silently as device owner, else through Android's question. */
        @JavascriptInterface
        fun updateNow() {
            Updater.install(this@MainActivity)
        }

        /** The screen the app was opened for ("block", "lock", "relock" or ""), once. */
        @JavascriptInterface
        fun takeScreen(): String = pendingScreen.also { pendingScreen = "" }

        /** Open the newest app's download (only that address) in the phone's browser. */
        @JavascriptInterface
        fun openDownload() {
            runOnUiThread {
                startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(APP_DOWNLOAD)))
            }
        }

        /**
         * Call the phone library on another thread (it may wait for the AI); the answer comes back
         * as `window.nativeReply(callId, text)` with `{"result": …}` or `{"error": "…"}`.
         */
        @JavascriptInterface
        fun call(callId: String, method: String, params: String) {
            requests.execute {
                val problem = PhoneApplication.startProblem
                val reply = try {
                    if (problem.isNotEmpty()) {
                        JSONObject().put("error", "앱의 라이브러리가 시작하지 못했습니다: $problem").toString()
                    } else {
                        Native.call(method, params)
                    }
                } catch (error: Throwable) {
                    JSONObject().put("error", error.toString()).toString()
                }
                val script = "window.nativeReply(${JSONObject.quote(callId)}, ${JSONObject.quote(reply)})"
                runOnUiThread { if (!isDestroyed) webView.evaluateJavascript(script, null) }
            }
        }
    }
}

/** Where the newest phone app is (the same address the PC's Focus app shows as a QR code). */
const val APP_DOWNLOAD =
    "https://github.com/KomaSeo/Digital_Wellbeing_Extensible/releases/download/phone-latest/DigitalWellbeing-Phone.apk"
