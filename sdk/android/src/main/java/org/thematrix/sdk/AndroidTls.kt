package org.thematrix.sdk

import android.content.Context

/** Initialize Android's platform trust manager before Matrix Connect or Restore. */
object AndroidTls {
    @JvmStatic
    private external fun initializeNative(context: Context)

    @Synchronized
    fun initialize(context: Context) {
        val app = context.applicationContext
        // Fail before sending credentials if the archive consumer omitted the runtime dependency.
        app.classLoader.loadClass("org.rustls.platformverifier.CertificateVerifier")
        System.loadLibrary("thematrix_ffi")
        initializeNative(app)
    }
}
