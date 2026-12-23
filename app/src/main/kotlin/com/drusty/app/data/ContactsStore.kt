package com.drusty.app.data

import android.content.Context
import org.json.JSONException
import org.json.JSONObject

/**
 * App-private persistence of contact labels keyed by device contact id.
 * Stores the vault alias + label + pinned mode + blacklist intent only —
 * never a raw phone number.
 */
interface ContactsStore {
    fun load(): Map<String, ContactMapping>

    fun save(mappings: Map<String, ContactMapping>)

    fun clear()
}

/** SharedPreferences-backed store serializing mappings as JSON. */
class PrefsContactsStore(
    context: Context,
) : ContactsStore {
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    override fun load(): Map<String, ContactMapping> {
        val raw = prefs.getString(KEY_MAPPINGS, null) ?: return emptyMap()
        return try {
            parseMappings(JSONObject(raw))
        } catch (ignored: JSONException) {
            emptyMap()
        }
    }

    private fun parseMappings(root: JSONObject): Map<String, ContactMapping> {
        val result = LinkedHashMap<String, ContactMapping>()
        val keys = root.keys()
        while (keys.hasNext()) {
            val contactId = keys.next()
            val item = root.optJSONObject(contactId)
            val label = item?.optString("label").orEmpty()
            if (item != null && label.isNotEmpty()) {
                result[contactId] =
                    ContactMapping(
                        alias = item.optString("alias").takeIf { it.isNotEmpty() },
                        label = label,
                        pinnedMode = item.optString("pinned_mode").takeIf { it.isNotEmpty() },
                        blocked = item.optBoolean("blocked", false),
                        synced = item.optBoolean("synced", false),
                    )
            }
        }
        return result
    }

    override fun save(mappings: Map<String, ContactMapping>) {
        val root = JSONObject()
        for ((contactId, mapping) in mappings) {
            val item = JSONObject().put("label", mapping.label)
            mapping.alias?.let { item.put("alias", it) }
            mapping.pinnedMode?.let { item.put("pinned_mode", it) }
            item.put("blocked", mapping.blocked)
            item.put("synced", mapping.synced)
            root.put(contactId, item)
        }
        prefs.edit().putString(KEY_MAPPINGS, root.toString()).apply()
    }

    override fun clear() {
        prefs.edit().remove(KEY_MAPPINGS).apply()
    }

    private companion object {
        const val PREFS_NAME = "drusty_contacts"
        const val KEY_MAPPINGS = "mappings"
    }
}
