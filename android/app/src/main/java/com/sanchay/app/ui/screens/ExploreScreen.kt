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
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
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
import com.sanchay.app.data.BrandSummary
import com.sanchay.app.data.SanchayApi
import com.sanchay.app.data.apiCall
import com.sanchay.app.ui.components.BalanceChip
import com.sanchay.app.ui.components.ErrorState
import com.sanchay.app.ui.components.LoadingState
import com.sanchay.app.ui.components.MonogramTile
import com.sanchay.app.ui.components.ScreenHeader
import com.sanchay.app.ui.theme.CardSurface
import com.sanchay.app.ui.theme.Hairline
import com.sanchay.app.ui.theme.Ink
import com.sanchay.app.ui.theme.Muted
import com.sanchay.app.ui.theme.Paper

private sealed interface ExploreUiState {
    data object Loading : ExploreUiState
    data class Ready(val brands: List<BrandSummary>) : ExploreUiState
    data class Failed(val message: String) : ExploreUiState
}

@Composable
fun ExploreScreen(
    onOpenBrand: (Int) -> Unit,
    onLogout: () -> Unit,
) {
    val context = LocalContext.current
    val api = remember(context) { SanchayApi.service(context) }

    var state by remember { mutableStateOf<ExploreUiState>(ExploreUiState.Loading) }
    var reloadKey by remember { mutableIntStateOf(0) }

    LaunchedEffect(reloadKey) {
        state = ExploreUiState.Loading
        state = when (val result = apiCall { api.brands() }) {
            is ApiResult.Success -> ExploreUiState.Ready(result.value.brands)
            is ApiResult.Failure -> ExploreUiState.Failed(result.message)
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(Paper),
    ) {
        ScreenHeader(
            overline = "Explore",
            title = "Brands on Sanchay",
            subtitle = "Earn credits with a brand, then spend them there.",
            onLogout = onLogout,
        )
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
        ) {
            when (val current = state) {
                ExploreUiState.Loading -> LoadingState(Modifier.fillMaxSize())
                is ExploreUiState.Failed -> ErrorState(
                    message = current.message,
                    onRetry = { reloadKey++ },
                    modifier = Modifier.fillMaxSize(),
                )
                is ExploreUiState.Ready -> {
                    if (current.brands.isEmpty()) {
                        EmptyBrands(Modifier.fillMaxSize())
                    } else {
                        LazyColumn(
                            modifier = Modifier.fillMaxSize(),
                            contentPadding = PaddingValues(start = 20.dp, end = 20.dp, top = 8.dp, bottom = 28.dp),
                            verticalArrangement = Arrangement.spacedBy(14.dp),
                        ) {
                            items(items = current.brands, key = { it.id }) { brand ->
                                BrandRowCard(
                                    brand = brand,
                                    onClick = { onOpenBrand(brand.id) },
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
private fun BrandRowCard(brand: BrandSummary, onClick: () -> Unit) {
    Surface(
        onClick = onClick,
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(20.dp),
        color = CardSurface,
        border = BorderStroke(1.dp, Hairline),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            MonogramTile(name = brand.name, seed = brand.id, size = 52.dp)
            Spacer(Modifier.width(14.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = brand.name,
                    fontFamily = FontFamily.Serif,
                    fontWeight = FontWeight.Bold,
                    fontSize = 19.sp,
                    color = Ink,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Spacer(Modifier.height(3.dp))
                Text(
                    text = if (brand.product_count == 1) "1 product" else "${brand.product_count} products",
                    fontSize = 12.5.sp,
                    color = Muted,
                )
            }
            Spacer(Modifier.width(10.dp))
            BalanceChip(balancePaise = brand.balance_paise)
        }
    }
}

@Composable
private fun EmptyBrands(modifier: Modifier = Modifier) {
    Column(
        modifier = modifier.padding(horizontal = 36.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text(
            text = "No brands yet",
            fontFamily = FontFamily.Serif,
            fontWeight = FontWeight.Bold,
            fontSize = 24.sp,
            color = Ink,
        )
        Spacer(Modifier.height(8.dp))
        Text(
            text = "Brands will appear here as soon as they join Sanchay.",
            fontSize = 14.sp,
            lineHeight = 21.sp,
            color = Muted,
            textAlign = TextAlign.Center,
        )
    }
}
