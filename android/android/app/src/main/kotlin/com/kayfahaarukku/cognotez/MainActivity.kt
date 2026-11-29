package com.kayfahaarukku.cognotez

import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

class MainActivity : FlutterActivity() {
    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "cognotez/crypto")
            .setMethodCallHandler { call, result ->
                if (call.method != "pbkdf2Sha256") {
                    result.notImplemented()
                    return@setMethodCallHandler
                }
                val password = call.argument<ByteArray>("password")
                val salt = call.argument<ByteArray>("salt")
                val iterations = call.argument<Int>("iterations")
                val length = call.argument<Int>("length")
                if (password == null || salt == null || iterations == null || length == null ||
                    iterations < 1 || length < 1
                ) {
                    result.error("bad_args", "password, salt, iterations and length are required", null)
                    return@setMethodCallHandler
                }
                // 600 000 HMAC rounds take a second or more: keep them off the main thread.
                Thread {
                    try {
                        val key = pbkdf2Sha256(password, salt, iterations, length)
                        runOnUiThread { result.success(key) }
                    } catch (e: Exception) {
                        runOnUiThread { result.error("kdf_failed", e.message, null) }
                    }
                }.start()
            }
    }

    // PBKDF2 (RFC 8018) by hand over the raw password bytes: PBEKeySpec would re-encode the password.
    private fun pbkdf2Sha256(password: ByteArray, salt: ByteArray, iterations: Int, length: Int): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(password, "HmacSHA256"))
        val out = ByteArray(length)
        val blocks = (length + 31) / 32
        for (i in 1..blocks) {
            mac.update(salt)
            mac.update(
                byteArrayOf((i ushr 24).toByte(), (i ushr 16).toByte(), (i ushr 8).toByte(), i.toByte())
            )
            var u = mac.doFinal()
            val t = u.copyOf()
            for (j in 1 until iterations) {
                u = mac.doFinal(u)
                for (k in t.indices) t[k] = (t[k].toInt() xor u[k].toInt()).toByte()
            }
            val start = (i - 1) * 32
            System.arraycopy(t, 0, out, start, minOf(32, length - start))
        }
        return out
    }
}
