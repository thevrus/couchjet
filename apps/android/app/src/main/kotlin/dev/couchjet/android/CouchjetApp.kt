package dev.couchjet.android

import android.app.Application
import android.util.Log
import uniffi.rp_ffi.psnUseTokenStore

/**
 * Process start, before any activity: the PSN sign-in gets its home ([KeystoreTokenStore])
 * before Home or a restored stream screen can ask PlayStation Network anything. Without it
 * rp-psn has nowhere to keep a sign-in on Android, and play over the internet is off.
 */
class CouchjetApp : Application() {
    override fun onCreate() {
        super.onCreate()
        try {
            psnUseTokenStore(KeystoreTokenStore(this))
        } catch (e: Throwable) {
            // A library that failed to load: the rest of the app says so where it is used.
            Log.w("Couchjet", "PSN sign-in store unavailable: ${e.javaClass.simpleName}")
        }
        // Crashes are kept on this device for Settings › Help › Copy report; never sent.
        LastCrash.start(this)
    }
}
