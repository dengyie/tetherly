package app.tetherly

import android.app.Activity
import android.app.Application
import android.os.Bundle
import app.tetherly.pro.ProEngineManager

class TetherlyApp : Application() {
    val session: NodeSession by lazy { NodeSession(this) }
    private val visibilityPolicy = ForegroundVisibilityPolicy()

    private val activityLifecycleCallbacks = object : ActivityLifecycleCallbacks {
        override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) = Unit

        override fun onActivityStarted(activity: Activity) = Unit

        override fun onActivityResumed(activity: Activity) {
            visibilityPolicy.onActivityResumed(
                activityKey = System.identityHashCode(activity),
                isMainActivity = activity is MainActivity,
            )
            syncVisibility()
        }

        override fun onActivityPaused(activity: Activity) {
            visibilityPolicy.onActivityPaused(System.identityHashCode(activity))
            syncVisibility()
        }

        override fun onActivityStopped(activity: Activity) = Unit

        override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) = Unit

        override fun onActivityDestroyed(activity: Activity) {
            visibilityPolicy.onActivityDestroyed(System.identityHashCode(activity))
            syncVisibility()
        }

        private fun syncVisibility() {
            ForegroundKeep.setUiVisibility(
                uiForeground = visibilityPolicy.isUiForeground,
                mainForeground = visibilityPolicy.isMainForeground,
                ctx = applicationContext,
            )
        }
    }

    override fun onCreate() {
        super.onCreate()
        instance = this
        registerActivityLifecycleCallbacks(activityLifecycleCallbacks)
        ProEngineManager.init(this)
        AndroidUpdater.init(this)
        session.setRdAudioEnabled(Prefs(this).rdAudioEnabled)
        // §172 field finding: a force-stopped or updated app used to sit on
        // the connect form until the user tapped 保存并连接 again. A paired
        // install re-attaches here; the native loop owns retry/backoff, and
        // ForegroundKeep.start from the listener path is idempotent through
        // NodeSession.ensureStarted.
        if (session.shouldAutoStart()) session.ensureStarted()
    }

    companion object {
        lateinit var instance: TetherlyApp
            private set
    }
}
