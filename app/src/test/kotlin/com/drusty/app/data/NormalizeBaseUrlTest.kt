package com.drusty.app.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class NormalizeBaseUrlTest {
    @Test
    fun addsHttpSchemeWhenMissing() {
        assertEquals("http://100.64.0.10:8081", normalizeBaseUrl("100.64.0.10:8081"))
    }

    @Test
    fun trimsWhitespaceAndTrailingSlash() {
        assertEquals("http://100.64.0.10:8081", normalizeBaseUrl("  100.64.0.10:8081/  "))
    }

    @Test
    fun keepsHttpsTailnetHost() {
        assertEquals("https://drusty.tail1234.ts.net", normalizeBaseUrl("https://drusty.tail1234.ts.net/"))
    }

    @Test
    fun rejectsBlankQueryAndFragment() {
        assertNull(normalizeBaseUrl("   "))
        assertNull(normalizeBaseUrl("http://host:8081/?next=1"))
        assertNull(normalizeBaseUrl("http://host:8081/#frag"))
    }
}
