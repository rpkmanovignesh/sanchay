package com.sanchay.app.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext
import androidx.navigation.NavHostController
import androidx.navigation.NavType
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import androidx.navigation.navArgument
import com.sanchay.app.data.SessionStore
import com.sanchay.app.ui.screens.AuthScreen
import com.sanchay.app.ui.screens.ShopScreen

private const val ROUTE_AUTH = "auth"
private const val ROUTE_WALLET = "main/wallet"
private const val ROUTE_EXPLORE = "main/explore"
private const val ROUTE_SHOP = "shop/{brandId}"

@Composable
fun AppRoot() {
    val context = LocalContext.current
    val session = remember(context) { SessionStore(context) }
    val navController = rememberNavController()
    val startDestination = remember { if (session.isLoggedIn) ROUTE_WALLET else ROUTE_AUTH }

    val logout: () -> Unit = {
        session.clear()
        navController.navigate(ROUTE_AUTH) {
            popUpTo(ROUTE_WALLET) { inclusive = true }
            launchSingleTop = true
        }
    }

    NavHost(
        navController = navController,
        startDestination = startDestination,
    ) {
        composable(ROUTE_AUTH) {
            AuthScreen(
                onAuthenticated = {
                    navController.navigate(ROUTE_WALLET) {
                        popUpTo(ROUTE_AUTH) { inclusive = true }
                        launchSingleTop = true
                    }
                },
            )
        }

        composable(ROUTE_WALLET) {
            MainScaffold(
                selectedTab = MainTab.Wallet,
                onSelectTab = { tab -> navigateToTab(navController, tab) },
                onOpenBrand = { brandId -> navController.navigate("shop/$brandId") },
                onLogout = logout,
            )
        }

        composable(ROUTE_EXPLORE) {
            MainScaffold(
                selectedTab = MainTab.Explore,
                onSelectTab = { tab -> navigateToTab(navController, tab) },
                onOpenBrand = { brandId -> navController.navigate("shop/$brandId") },
                onLogout = logout,
            )
        }

        composable(
            route = ROUTE_SHOP,
            arguments = listOf(navArgument("brandId") { type = NavType.IntType }),
        ) { backStackEntry ->
            val brandId = backStackEntry.arguments?.getInt("brandId") ?: 0
            ShopScreen(
                brandId = brandId,
                onBack = { navController.popBackStack() },
                onLogout = logout,
            )
        }
    }
}

private fun navigateToTab(navController: NavHostController, tab: MainTab) {
    val route = if (tab == MainTab.Wallet) ROUTE_WALLET else ROUTE_EXPLORE
    navController.navigate(route) {
        popUpTo(ROUTE_WALLET) { saveState = true }
        launchSingleTop = true
        restoreState = true
    }
}
