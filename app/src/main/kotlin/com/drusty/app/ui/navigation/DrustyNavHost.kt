package com.drusty.app.ui.navigation

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.navigation.NavGraphBuilder
import androidx.navigation.NavHostController
import androidx.navigation.NavType
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.currentBackStackEntryAsState
import androidx.navigation.compose.rememberNavController
import androidx.navigation.navArgument
import com.drusty.app.call.CallLaunch
import com.drusty.app.data.isCallId
import com.drusty.app.ui.call.CallScreen
import com.drusty.app.ui.contacts.ContactsScreen
import com.drusty.app.ui.digest.DigestScreen
import com.drusty.app.ui.home.HomeScreen
import com.drusty.app.ui.login.LoginScreen
import com.drusty.app.ui.notifications.NotificationsScreen

/** App navigation graph: login, home, feature screens and call deep link. */
@Composable
fun DrustyNavHost(
    navController: NavHostController = rememberNavController(),
    pendingCall: CallLaunch? = null,
    onPendingCallConsumed: () -> Unit = {},
) {
    val backStackEntry by navController.currentBackStackEntryAsState()
    val currentRoute = backStackEntry?.destination?.route
    LaunchedEffect(pendingCall, currentRoute) {
        if (pendingCall != null && currentRoute != null && currentRoute != Routes.LOGIN) {
            val route = Routes.callRoute(pendingCall)
            onPendingCallConsumed()
            if (currentRoute == Routes.CALL) {
                navController.navigate(route) {
                    popUpTo(Routes.CALL) { inclusive = true }
                }
            } else {
                navController.navigate(route)
            }
        }
    }
    NavHost(navController = navController, startDestination = Routes.LOGIN) {
        mainDestinations(navController, pendingCall, onPendingCallConsumed)
        callDestination(navController)
    }
}

private fun NavGraphBuilder.mainDestinations(
    navController: NavHostController,
    pendingCall: CallLaunch?,
    onPendingCallConsumed: () -> Unit,
) {
    composable(Routes.LOGIN) {
        LoginScreen(
            onLoggedIn = {
                val pending = pendingCall
                if (pending != null) {
                    onPendingCallConsumed()
                    navController.navigate(Routes.callRoute(pending)) {
                        popUpTo(Routes.LOGIN) { inclusive = true }
                    }
                } else {
                    navController.navigate(Routes.HOME) {
                        popUpTo(Routes.LOGIN) { inclusive = true }
                    }
                }
            },
        )
    }
    composable(Routes.HOME) {
        HomeScreen(
            onLoggedOut = {
                navController.navigate(Routes.LOGIN) {
                    popUpTo(Routes.HOME) { inclusive = true }
                }
            },
            onOpenContacts = { navController.navigate(Routes.CONTACTS) },
            onOpenDigest = { navController.navigate(Routes.DIGEST) },
            onOpenNotifications = { navController.navigate(Routes.NOTIFICATIONS) },
        )
    }
    composable(Routes.CONTACTS) {
        ContactsScreen(onBack = { navController.popBackStack() })
    }
    composable(Routes.DIGEST) {
        DigestScreen(onBack = { navController.popBackStack() })
    }
    composable(Routes.NOTIFICATIONS) {
        NotificationsScreen(onBack = { navController.popBackStack() })
    }
}

private fun NavGraphBuilder.callDestination(navController: NavHostController) {
    composable(
        route = Routes.CALL,
        arguments =
            listOf(
                navArgument(Routes.ARG_CALL_SID) { type = NavType.StringType },
                navArgument(Routes.ARG_CALL_ID) {
                    type = NavType.StringType
                    defaultValue = ""
                },
                navArgument(Routes.ARG_TITLE) {
                    type = NavType.StringType
                    defaultValue = ""
                },
                navArgument(Routes.ARG_BODY) {
                    type = NavType.StringType
                    defaultValue = ""
                },
            ),
    ) { entry ->
        val callSid = entry.arguments?.getString(Routes.ARG_CALL_SID).orEmpty()
        val callId = entry.arguments?.getString(Routes.ARG_CALL_ID)?.takeIf { isCallId(it) }
        val launch =
            CallLaunch(
                callSid = callSid,
                callId = callId,
                title = entry.arguments?.getString(Routes.ARG_TITLE).orEmpty(),
                body = entry.arguments?.getString(Routes.ARG_BODY).orEmpty(),
            )
        CallScreen(
            launch = launch,
            onFinished = {
                if (!navController.popBackStack()) {
                    navController.navigate(Routes.HOME) {
                        popUpTo(Routes.CALL) { inclusive = true }
                    }
                }
            },
        )
    }
}
