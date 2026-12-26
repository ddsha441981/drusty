package com.drusty.app.ui.notifications

import com.drusty.app.notifications.FcmTokenProvider
import com.drusty.app.notifications.NotificationSettingsGateway
import com.drusty.app.testing.MainDispatcherRule
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private class FakeGateway : NotificationSettingsGateway {
    var notificationsAllowed: Boolean = false
    var dndAccessGranted: Boolean = false
    var syncs: Int = 0

    override fun notificationsAllowed(): Boolean = notificationsAllowed

    override fun dndAccessGranted(): Boolean = dndAccessGranted

    override fun syncChannels() {
        syncs += 1
    }
}

private class FakeTokenProvider(
    var cachedToken: String? = null,
) : FcmTokenProvider {
    var freshToken: String? = null
    var gate: CompletableDeferred<Unit>? = null
    var refreshes: Int = 0

    override fun cached(): String? = cachedToken

    override suspend fun refresh(): String? {
        refreshes += 1
        gate?.await()
        if (freshToken != null) cachedToken = freshToken
        return freshToken ?: cachedToken
    }
}

@OptIn(ExperimentalCoroutinesApi::class)
class NotificationsViewModelTest {
    @get:Rule
    val mainDispatcherRule = MainDispatcherRule()

    @Test
    fun screenOpenRefreshesStatusesAndFetchesToken() =
        runTest {
            val gateway = FakeGateway().apply { notificationsAllowed = true }
            val provider = FakeTokenProvider().apply { freshToken = "tok-fresh" }
            val vm = NotificationsViewModel(gateway, provider)
            vm.onScreenOpen()
            advanceUntilIdle()
            assertEquals(1, gateway.syncs)
            assertTrue(vm.state.value.notificationsAllowed)
            assertFalse(vm.state.value.dndAccessGranted)
            assertEquals("tok-fresh", vm.state.value.token)
            assertFalse(vm.state.value.tokenBusy)
            assertEquals(1, provider.refreshes)
        }

    @Test
    fun refreshPicksUpPermissionAndDndChanges() =
        runTest {
            val gateway = FakeGateway()
            val provider = FakeTokenProvider(cachedToken = "tok-cached")
            val vm = NotificationsViewModel(gateway, provider)
            vm.refresh()
            assertEquals("tok-cached", vm.state.value.token)
            assertEquals(0, provider.refreshes)
            gateway.notificationsAllowed = true
            gateway.dndAccessGranted = true
            vm.refresh()
            assertTrue(vm.state.value.notificationsAllowed)
            assertTrue(vm.state.value.dndAccessGranted)
        }

    @Test
    fun refreshTokenGuardsAgainstConcurrentFetches() =
        runTest {
            val gateway = FakeGateway()
            val gate = CompletableDeferred<Unit>()
            val provider =
                FakeTokenProvider(cachedToken = "tok-old").apply {
                    freshToken = "tok-new"
                    this.gate = gate
                }
            val vm = NotificationsViewModel(gateway, provider)
            vm.refreshToken()
            assertTrue(vm.state.value.tokenBusy)
            vm.refreshToken()
            gate.complete(Unit)
            advanceUntilIdle()
            assertEquals(1, provider.refreshes)
            assertEquals("tok-new", vm.state.value.token)
            assertFalse(vm.state.value.tokenBusy)
        }
}
