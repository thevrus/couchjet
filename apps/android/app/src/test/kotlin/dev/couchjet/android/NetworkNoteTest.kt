package dev.couchjet.android

import uniffi.rp_ffi.NetworkCheck
import uniffi.rp_ffi.NetworkMapping
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class NetworkNoteTest {
    private fun note(mapping: NetworkMapping, carrierNat: Boolean = false) = networkNote(NetworkCheck(mapping, carrierNat))

    @Test
    fun `one port for every destination says it should work`() {
        assertEquals("Internet play should work from this network.", note(NetworkMapping.ENDPOINT_INDEPENDENT))
        assertEquals("Internet play should work from this network.", note(NetworkMapping.NO_NAT))
    }

    @Test
    fun `a port per destination warns`() {
        assertEquals(
            "Internet play may not connect here. This network's NAT changes the port for each connection.",
            note(NetworkMapping.ENDPOINT_DEPENDENT),
        )
    }

    @Test
    fun `carrier NAT warns even when the mapping looks fine`() {
        assertEquals(
            "Internet play may not connect here. This network shares one internet address with other customers, as mobile data often does.",
            note(NetworkMapping.ENDPOINT_INDEPENDENT, carrierNat = true),
        )
    }

    @Test
    fun `no answer says blocked or offline`() {
        assertEquals("No answer came back. This network may block internet play, or it is offline.", note(NetworkMapping.BLOCKED))
    }

    @Test
    fun `no sentence uses a semicolon`() {
        for (m in NetworkMapping.entries) for (c in listOf(false, true)) assertFalse(note(m, c).contains(';'))
    }
}
