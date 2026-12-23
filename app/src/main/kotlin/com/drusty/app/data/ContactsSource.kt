package com.drusty.app.data

import android.content.Context
import android.provider.ContactsContract
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** On-device contacts reader; raw numbers stay on the device. */
interface ContactsSource {
    /** Loads device contacts with phone numbers, sorted by display name. */
    suspend fun load(): List<DeviceContact>
}

/** Reads `ContactsContract` phone rows; callers must hold `READ_CONTACTS`. */
class AndroidContactsSource(
    private val context: Context,
) : ContactsSource {
    override suspend fun load(): List<DeviceContact> =
        withContext(Dispatchers.IO) {
            val byId = LinkedHashMap<String, DeviceContact>()
            val projection =
                arrayOf(
                    ContactsContract.CommonDataKinds.Phone.CONTACT_ID,
                    ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME,
                    ContactsContract.CommonDataKinds.Phone.NUMBER,
                )
            context.contentResolver
                .query(
                    ContactsContract.CommonDataKinds.Phone.CONTENT_URI,
                    projection,
                    null,
                    null,
                    "${ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME} ASC",
                )?.use { cursor ->
                    val idIndex = cursor.getColumnIndexOrThrow(ContactsContract.CommonDataKinds.Phone.CONTACT_ID)
                    val nameIndex = cursor.getColumnIndexOrThrow(ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME)
                    val numberIndex = cursor.getColumnIndexOrThrow(ContactsContract.CommonDataKinds.Phone.NUMBER)
                    while (cursor.moveToNext()) {
                        val id = cursor.getString(idIndex)
                        val number = cursor.getString(numberIndex)?.trim().orEmpty()
                        if (id != null && number.isNotEmpty() && !byId.containsKey(id)) {
                            val name =
                                cursor
                                    .getString(nameIndex)
                                    ?.trim()
                                    .orEmpty()
                                    .ifEmpty { number }
                            byId[id] = DeviceContact(id = id, displayName = name, number = number)
                        }
                    }
                }
            byId.values.toList()
        }
}
