package com.drusty.app.data

import android.content.Context
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/** App-private cache of the last digest feed for offline viewing. */
interface DigestCache {
    fun load(): CachedDigest?

    fun save(
        calls: List<DigestCall>,
        fetchedAt: Long,
    )
}

/** SharedPreferences-backed cache serializing the alias-only feed as JSON. */
class PrefsDigestCache(
    context: Context,
) : DigestCache {
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    override fun load(): CachedDigest? {
        val raw = prefs.getString(KEY_FEED, null) ?: return null
        return try {
            cachedFromJson(JSONObject(raw))
        } catch (ignored: JSONException) {
            null
        }
    }

    override fun save(
        calls: List<DigestCall>,
        fetchedAt: Long,
    ) {
        val array = JSONArray()
        for (call in calls) {
            array.put(digestCallJson(call))
        }
        val root = JSONObject().put("fetched_at", fetchedAt).put("calls", array)
        prefs.edit().putString(KEY_FEED, root.toString()).apply()
    }

    private fun cachedFromJson(root: JSONObject): CachedDigest? {
        val array = root.optJSONArray("calls") ?: return null
        val calls = (0 until array.length()).map { index -> parseDigestCall(array.getJSONObject(index)) }
        return CachedDigest(calls = calls, fetchedAt = root.optLong("fetched_at", 0L))
    }

    private companion object {
        const val PREFS_NAME = "drusty_digest"
        const val KEY_FEED = "feed"
    }
}
