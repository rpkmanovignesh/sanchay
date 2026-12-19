package com.sanchay.app.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ChevronRight
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.sanchay.app.data.ApiResult
import com.sanchay.app.data.SanchayApi
import com.sanchay.app.data.WalletActivity
import com.sanchay.app.data.WalletEntry
import com.sanchay.app.data.apiCall
import com.sanchay.app.data.formatDateLabel
import com.sanchay.app.data.formatRupees
import com.sanchay.app.data.formatSignedRupees
import com.sanchay.app.ui.components.ErrorState
import com.sanchay.app.ui.components.LoadingState
import com.sanchay.app.ui.components.MonogramTile
import com.sanchay.app.ui.components.Overline
import com.sanchay.app.ui.components.PillButton
import com.sanchay.app.ui.components.SanchayMark
import com.sanchay.app.ui.components.ScreenHeader
import com.sanchay.app.ui.theme.CardSurface
import com.sanchay.app.ui.theme.CreditText
import com.sanchay.app.ui.theme.ExpenseText
import com.sanchay.app.ui.theme.Hairline
import com.sanchay.app.ui.theme.Ink
import com.sanchay.app.ui.theme.Muted
import com.sanchay.app.ui.theme.Paper

private sealed interface WalletUiState {
    data object Loading : WalletUiState
    data class Ready(val entries: List<WalletEntry>) : WalletUiState
    data class Failed(val message: String) : WalletUiState
}

@Composable
fun WalletScreen(
    firstName: String,
    onOpenBrand: (Int) -> Unit,
    onExplore: () -> Unit,
    onLogout: () -> Unit,
) {
    val context = LocalContext.current
    val api = remember(context) { SanchayApi.service(context) }

    var state by remember { mutableStateOf<WalletUiState>(WalletUiState.Loading) }
    var reloadKey by remember { mutableIntStateOf(0) }

    LaunchedEffect(reloadKey) {
        state = WalletUiState.Loading
        state = when (val result = apiCall { api.wallet() }) {
            is ApiResult.Success -> WalletUiState.Ready(result.value.wallet)
            is ApiResult.Failure -> WalletUiState.Failed(result.message)
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(Paper),
    ) {
        ScreenHeader(
            overline = "Wallet",
            title = if (firstName.isBlank()) "Namaste" else "Namaste, $firstName",
            subtitle = "Credits stay with each brand. Choose one to spend.",
            onLogout = onLogout,
        )
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
        ) {
            when (val current = state) {
                WalletUiState.Loading -> LoadingState(Modifier.fillMaxSize())
                is WalletUiState.Failed -> ErrorState(
                    message = current.message,
                    onRetry = { reloadKey++ },
                    modifier = Modifier.fillMaxSize(),
                )
                is WalletUiState.Ready -> {
                    if (current.entries.isEmpty()) {
                        EmptyWallet(
                            onExplore = onExplore,
                            modifier = Modifier.fillMaxSize(),
                        )
                    } else {
                        LazyColumn(
                            modifier = Modifier.fillMaxSize(),
                            contentPadding = PaddingValues(start = 20.dp, end = 20.dp, top = 8.dp, bottom = 28.dp),
                            verticalArrangement = Arrangement.spacedBy(16.dp),
                        ) {
                            items(items = current.entries, key = { it.brand_id }) { entry ->
                                WalletBrandCard(
                                    entry = entry,
                                    onClick = { onOpenBrand(entry.brand_id) },
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun WalletBrandCard(entry: WalletEntry, onClick: () -> Unit) {
    Surface(
        onClick = onClick,
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(20.dp),
        color = CardSurface,
        border = BorderStroke(1.dp, Hairline),
    ) {
        Column(modifier = Modifier.padding(horizontal = 18.dp, vertical = 18.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                MonogramTile(name = entry.brand_name, seed = entry.brand_id)
                Spacer(Modifier.width(12.dp))
                Text(
                    text = entry.brand_name,
                    modifier = Modifier.weight(1f),
                    fontFamily = FontFamily.Serif,
                    fontWeight = FontWeight.Bold,
                    fontSize = 20.sp,
                    color = Ink,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Spacer(Modifier.width(8.dp))
                Icon(
                    imageVector = Icons.Filled.ChevronRight,
                    contentDescription = null,
                    tint = Muted,
                    modifier = Modifier.size(20.dp),
                )
            }

            Spacer(Modifier.height(18.dp))
            Overline("Credits")
            Spacer(Modifier.height(2.dp))
            Text(
                text = formatRupees(entry.balance_paise.toLong()),
                fontFamily = FontFamily.Serif,
                fontWeight = FontWeight.Bold,
                fontSize = 34.sp,
                lineHeight = 40.sp,
                letterSpacing = (-0.4).sp,
                color = Ink,
            )

            if (entry.recent.isNotEmpty()) {
                Spacer(Modifier.height(14.dp))
                HorizontalDivider(color = Hairline, thickness = 1.dp)
                Spacer(Modifier.height(12.dp))
                Column(verticalArrangement = Arrangement.spacedBy(11.dp)) {
                    entry.recent.take(4).forEach { activity ->
                        ActivityRow(activity = activity)
                    }
                }
            }
        }
    }
}

@Composable
private fun ActivityRow(activity: WalletActivity) {
    val meta = listOf(kindLabel(activity.kind), formatDateLabel(activity.created_at))
        .filter { it.isNotBlank() }
        .joinToString(" · ")
    val amountColor = when {
        activity.amount_paise > 0 -> CreditText
        activity.amount_paise < 0 -> ExpenseText
        else -> Muted
    }

    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.Top,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = activity.reason.ifBlank { kindLabel(activity.kind) },
                fontSize = 13.sp,
                lineHeight = 18.sp,
                fontWeight = FontWeight.Medium,
                color = Ink,
            )
            if (meta.isNotBlank()) {
                Spacer(Modifier.height(2.dp))
                Text(
                    text = meta,
                    fontSize = 11.5.sp,
                    color = Muted,
                )
            }
        }
        Spacer(Modifier.width(12.dp))
        Text(
            text = formatSignedRupees(activity.amount_paise.toLong()),
            fontFamily = FontFamily.Serif,
            fontWeight = FontWeight.Bold,
            fontSize = 15.sp,
            color = amountColor,
        )
    }
}

private fun kindLabel(kind: String): String = when (kind) {
    "earned" -> "Earned"
    "winback" -> "Win-back"
    "spent" -> "Spent"
    "expired" -> "Expired"
    "adjusted" -> "Adjusted"
    else -> kind.replaceFirstChar { it.uppercase() }
}

@Composable
private fun EmptyWallet(onExplore: () -> Unit, modifier: Modifier = Modifier) {
    Column(
        modifier = modifier.padding(horizontal = 36.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        SanchayMark(size = 46.dp)
        Spacer(Modifier.height(18.dp))
        Text(
            text = "No credits yet",
            fontFamily = FontFamily.Serif,
            fontWeight = FontWeight.Bold,
            fontSize = 24.sp,
            color = Ink,
        )
        Spacer(Modifier.height(8.dp))
        Text(
            text = "Explore brands to see where you can earn and redeem credits.",
            fontSize = 14.sp,
            lineHeight = 21.sp,
            color = Muted,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(22.dp))
        PillButton(text = "Explore brands", onClick = onExplore)
    }
}
