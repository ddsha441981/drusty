package com.drusty.app.ui.digest

import com.drusty.app.data.DigestCall
import com.drusty.app.data.DigestError
import com.drusty.app.data.DigestLoad
import com.drusty.app.data.DigestRepository
import com.drusty.app.data.FeedbackResult
import com.drusty.app.testing.MainDispatcherRule
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import java.time.LocalDate
import java.time.ZoneId

private class FakeDigestRepository : DigestRepository {
    var loadResult: DigestLoad = DigestLoad.Fresh(emptyList(), 0L)
    var feedbackResult: FeedbackResult = FeedbackResult.Success("up")
    var loadCalls: Int = 0
    val feedbackPosts = mutableListOf<Pair<String, String>>()

    override suspend fun load(): DigestLoad {
        loadCalls += 1
        return loadResult
    }

    override suspend fun sendFeedback(
        callId: String,
        rating: String,
    ): FeedbackResult {
        feedbackPosts += callId to rating
        return feedbackResult
    }
}

@OptIn(ExperimentalCoroutinesApi::class)
class DigestViewModelTest {
    @get:Rule
    val mainDispatcherRule = MainDispatcherRule()

    private val zone = ZoneId.of("Asia/Kolkata")
    private val today = LocalDate.of(2026, 12, 24)

    private val first =
        DigestCall(
            id = "1",
            alias = "CALLER-1",
            mode = "normal",
            startedAt = "2026-12-24 04:00:00+00",
            urgencyMax = 0,
            summary = "Delivery call",
            actionItems = listOf("Call back"),
            reason = null,
            feedback = null,
        )
    private val second =
        DigestCall(
            id = "2",
            alias = "CALLER-2",
            mode = "interview",
            startedAt = "2026-12-24 10:00:00+00",
            urgencyMax = 3,
            summary = null,
            actionItems = emptyList(),
            reason = "job",
            feedback = null,
        )
    private val old =
        DigestCall(
            id = "3",
            alias = "CALLER-3",
            mode = "normal",
            startedAt = "2026-12-20 10:00:00+00",
            urgencyMax = 1,
            summary = "Old call",
            actionItems = emptyList(),
            reason = null,
            feedback = null,
        )

    private fun viewModel(repository: FakeDigestRepository): DigestViewModel =
        DigestViewModel(repository, zone) { today }

    @Test
    fun loadFreshBuildsDailyBannerForToday() =
        runTest {
            val repository =
                FakeDigestRepository().apply {
                    loadResult =
                        DigestLoad.Fresh(listOf(first, second, old), 1000L)
                }
            val vm = viewModel(repository)
            vm.load()
            advanceUntilIdle()
            val state = vm.state.value
            assertEquals(listOf(first, second, old), state.calls)
            assertEquals(1000L, state.fetchedAt)
            assertFalse(state.isCached)
            assertFalse(state.isLoading)
            assertNull(state.error)
            val daily = state.daily
            assertEquals(today, daily?.date)
            assertEquals(2, daily?.totalCalls)
            assertEquals(1, daily?.needingAttention)
            assertEquals(mapOf("interview" to 1, "normal" to 1), daily?.byMode)
            assertEquals(listOf("CALLER-2"), daily?.notableAliases)
        }

    @Test
    fun loadCachedSetsOfflineFlag() =
        runTest {
            val repository = FakeDigestRepository().apply { loadResult = DigestLoad.Cached(listOf(first), 500L) }
            val vm = viewModel(repository)
            vm.load()
            advanceUntilIdle()
            assertEquals(true, vm.state.value.isCached)
            assertEquals(500L, vm.state.value.fetchedAt)
            assertEquals(
                1,
                vm.state.value.daily
                    ?.totalCalls,
            )
        }

    @Test
    fun loadFailureSetsErrorAndKeepsEmptyState() =
        runTest {
            val repository = FakeDigestRepository().apply { loadResult = DigestLoad.Failure(DigestError.Network) }
            val vm = viewModel(repository)
            vm.load()
            advanceUntilIdle()
            assertEquals(DigestError.Network, vm.state.value.error)
            assertTrue(
                vm.state.value.calls
                    .isEmpty(),
            )
            assertFalse(vm.state.value.isLoading)
            vm.clearError()
            assertNull(vm.state.value.error)
        }

    @Test
    fun rateSuccessUpdatesRowFeedback() =
        runTest {
            val repository =
                FakeDigestRepository().apply {
                    loadResult =
                        DigestLoad.Fresh(
                            listOf(first, second),
                            1000L,
                        )
                }
            val vm = viewModel(repository)
            vm.load()
            advanceUntilIdle()
            vm.rate("1", "up")
            advanceUntilIdle()
            assertEquals(listOf("1" to "up"), repository.feedbackPosts)
            assertEquals(
                "up",
                vm.state.value.calls
                    .first { it.id == "1" }
                    .feedback,
            )
            assertNull(
                vm.state.value.calls
                    .first { it.id == "2" }
                    .feedback,
            )
            assertNull(vm.state.value.pendingCallId)
            assertNull(vm.state.value.feedbackError)
        }

    @Test
    fun rateFailureSetsFeedbackErrorWithoutChangingRows() =
        runTest {
            val repository =
                FakeDigestRepository().apply {
                    loadResult = DigestLoad.Fresh(listOf(first), 1000L)
                    feedbackResult = FeedbackResult.Failure(DigestError.Server(500))
                }
            val vm = viewModel(repository)
            vm.load()
            advanceUntilIdle()
            vm.rate("1", "down")
            advanceUntilIdle()
            assertEquals(DigestError.Server(500), vm.state.value.feedbackError)
            assertNull(
                vm.state.value.calls
                    .first()
                    .feedback,
            )
            assertNull(vm.state.value.pendingCallId)
        }
}
