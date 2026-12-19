package com.sanchay.app.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Logout
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.sanchay.app.data.ApiResult
import com.sanchay.app.data.BrandDetailResponse
import com.sanchay.app.data.Product
import com.sanchay.app.data.RedeemRequest
import com.sanchay.app.data.SanchayApi
import com.sanchay.app.data.apiCall
import com.sanchay.app.data.formatRupees
import com.sanchay.app.data.parseRupeesToPaise
import com.sanchay.app.data.rupeesInput
import com.sanchay.app.ui.components.BalanceChip
import com.sanchay.app.ui.components.CircleIconButton
import com.sanchay.app.ui.components.ErrorState
import com.sanchay.app.ui.components.LoadingState
import com.sanchay.app.ui.components.Overline
import com.sanchay.app.ui.components.PillButton
import com.sanchay.app.ui.theme.CardSurface
import com.sanchay.app.ui.theme.Danger
import com.sanchay.app.ui.theme.DangerSoft
import com.sanchay.app.ui.theme.Hairline
import com.sanchay.app.ui.theme.Ink
import com.sanchay.app.ui.theme.Marigold
import com.sanchay.app.ui.theme.MarigoldSoft
import com.sanchay.app.ui.theme.Muted
import com.sanchay.app.ui.theme.Paper
import com.sanchay.app.ui.theme.Pine
import com.sanchay.app.ui.theme.PineSoft
import com.sanchay.app.ui.theme.SoftNeutral
import kotlinx.coroutines.launch

private sealed interface ShopBanner {
    data class Success(val message: String) : ShopBanner
    data class Error(val message: String) : ShopBanner
}

@Composable
fun ShopScreen(
    brandId: Int,
    onBack: () -> Unit,
    onLogout: () -> Unit,
) {
    val context = LocalContext.current
    val api = remember(context) { SanchayApi.service(context) }
    val scope = rememberCoroutineScope()

    var detail by remember { mutableStateOf<BrandDetailResponse?>(null) }
    var loading by remember { mutableStateOf(true) }
    var loadError by remember { mutableStateOf<String?>(null) }
    var reloadKey by remember { mutableIntStateOf(0) }
    var redeemingId by remember { mutableStateOf<Int?>(null) }
    var banner by remember { mutableStateOf<ShopBanner?>(null) }
    val amounts = remember { mutableStateMapOf<Int, String>() }

    LaunchedEffect(reloadKey) {
        loading = true
        loadError = null
        when (val result = apiCall { api.brand(brandId) }) {
            is ApiResult.Success -> {
                val value = result.value
                detail = value
                amounts.clear()
                value.products.forEach { product ->
                    amounts[product.id] = rupeesInput(minOf(value.balance_paise, product.price_paise))
                }
            }
            is ApiResult.Failure -> {
                if (detail == null) loadError = result.message
            }
        }
        loading = false
    }

    fun submitRedeem(product: Product) {
        val snapshot = detail ?: return
        if (redeemingId != null) return
        val balance = snapshot.balance_paise
        val paise = parseRupeesToPaise(amounts[product.id].orEmpty())
        if (paise == null) {
            banner = ShopBanner.Error("Enter credits in rupees, like 25 or 25.50.")
            return
        }
        val problem = when {
            paise <= 0 -> "Enter an amount greater than zero."
            paise > product.price_paise ->
                "Credits can't exceed the product price (${formatRupees(product.price_paise.toLong())})."
            paise > balance ->
                "Only ${formatRupees(balance.toLong())} in credits are available at this brand."
            else -> null
        }
        if (problem != null) {
            banner = ShopBanner.Error(problem)
            return
        }

        scope.launch {
            redeemingId = product.id
            banner = null
            val result = apiCall {
                api.redeem(
                    RedeemRequest(
                        brand_id = brandId,
                        product_id = product.id,
                        credits_paise = paise,
                    )
                )
            }
            redeemingId = null
            banner = when (result) {
                is ApiResult.Success -> {
                    val redeemed = result.value
                    ShopBanner.Success(
                        "Redeemed ${formatRupees(redeemed.spent_paise.toLong())} on ${redeemed.product_name}. " +
                            "Paid ${formatRupees(redeemed.cash_paise.toLong())} by card. " +
                            "Earned ${formatRupees(redeemed.earned_paise.toLong())} credits."
                    )
                }
                is ApiResult.Failure -> ShopBanner.Error(result.message)
            }
            reloadKey++
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(Paper)
            .windowInsetsPadding(WindowInsets.safeDrawing)
            .imePadding(),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            CircleIconButton(
                icon = Icons.AutoMirrored.Filled.ArrowBack,
                contentDescription = "Back",
                onClick = onBack,
            )
            Spacer(Modifier.weight(1f))
            CircleIconButton(
                icon = Icons.Filled.Logout,
                contentDescription = "Log out",
                onClick = onLogout,
            )
        }

        val snapshot = detail
        when {
            loading && snapshot == null -> LoadingState(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f),
            )

            loadError != null && snapshot == null -> ErrorState(
                message = loadError ?: "",
                onRetry = { reloadKey++ },
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f),
            )

            snapshot != null -> {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 20.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = snapshot.brand.name,
                        modifier = Modifier.weight(1f),
                        fontFamily = FontFamily.Serif,
                        fontWeight = FontWeight.Bold,
                        fontSize = 28.sp,
                        lineHeight = 34.sp,
                        letterSpacing = (-0.3).sp,
                        color = Ink,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Spacer(Modifier.width(10.dp))
                    BalanceChip(balancePaise = snapshot.balance_paise)
                }
                Spacer(Modifier.height(6.dp))
                Text(
                    text = "Choose a product, then use as many credits as you like.",
                    modifier = Modifier.padding(horizontal = 20.dp),
                    fontSize = 13.sp,
                    lineHeight = 18.sp,
                    color = Muted,
                )

                if (snapshot.balance_paise <= 0) {
                    Spacer(Modifier.height(14.dp))
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 20.dp),
                        shape = RoundedCornerShape(18.dp),
                        color = MarigoldSoft,
                        border = BorderStroke(1.dp, Marigold.copy(alpha = 0.28f)),
                    ) {
                        Text(
                            text = "No credits at ${snapshot.brand.name} yet. Credits are earned here whenever " +
                                "${snapshot.brand.name} logs a purchase — come back after you shop in store.",
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 14.dp),
                            fontSize = 13.5.sp,
                            lineHeight = 19.sp,
                            fontWeight = FontWeight.Medium,
                            color = Ink,
                        )
                    }
                }

                val currentBanner = banner
                if (currentBanner != null) {
                    Spacer(Modifier.height(14.dp))
                    BannerCard(
                        banner = currentBanner,
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 20.dp),
                    )
                }

                Spacer(Modifier.height(16.dp))
                if (snapshot.products.isEmpty()) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = "No products in this shop yet.",
                            fontSize = 14.sp,
                            color = Muted,
                        )
                    }
                } else {
                    LazyColumn(
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f),
                        contentPadding = PaddingValues(start = 20.dp, end = 20.dp, bottom = 28.dp),
                        verticalArrangement = Arrangement.spacedBy(14.dp),
                    ) {
                        items(items = snapshot.products, key = { it.id }) { product ->
                            ProductCard(
                                product = product,
                                balancePaise = snapshot.balance_paise,
                                amount = amounts[product.id].orEmpty(),
                                onAmountChange = { newValue ->
                                    if (newValue.length <= 10) {
                                        amounts[product.id] = newValue
                                    }
                                },
                                onRedeem = { submitRedeem(product) },
                                enabled = !loading && redeemingId == null,
                                redeeming = redeemingId == product.id,
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ProductCard(
    product: Product,
    balancePaise: Int,
    amount: String,
    onAmountChange: (String) -> Unit,
    onRedeem: () -> Unit,
    enabled: Boolean,
    redeeming: Boolean,
) {
    val canUseCredits = balancePaise > 0

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(20.dp),
        color = CardSurface,
        border = BorderStroke(1.dp, Hairline),
    ) {
        Column(modifier = Modifier.padding(16.dp)) {
            Row(verticalAlignment = Alignment.Top) {
                Text(
                    text = product.name,
                    modifier = Modifier.weight(1f),
                    fontSize = 16.sp,
                    lineHeight = 22.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = Ink,
                )
                Spacer(Modifier.width(12.dp))
                Column(horizontalAlignment = Alignment.End) {
                    Overline("Price")
                    Spacer(Modifier.height(2.dp))
                    Text(
                        text = formatRupees(product.price_paise.toLong()),
                        fontFamily = FontFamily.Serif,
                        fontWeight = FontWeight.Bold,
                        fontSize = 19.sp,
                        color = Ink,
                    )
                }
            }

            Spacer(Modifier.height(14.dp))
            Row(verticalAlignment = Alignment.CenterVertically) {
                OutlinedTextField(
                    value = amount,
                    onValueChange = onAmountChange,
                    modifier = Modifier.weight(1f),
                    enabled = canUseCredits && enabled,
                    singleLine = true,
                    label = { Text("Use credits (₹)", fontSize = 12.sp) },
                    textStyle = TextStyle(
                        fontFamily = FontFamily.SansSerif,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = Ink,
                    ),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal),
                    shape = RoundedCornerShape(14.dp),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedTextColor = Ink,
                        unfocusedTextColor = Ink,
                        disabledTextColor = Muted,
                        focusedContainerColor = CardSurface,
                        unfocusedContainerColor = CardSurface,
                        disabledContainerColor = SoftNeutral,
                        cursorColor = Pine,
                        focusedBorderColor = Pine,
                        unfocusedBorderColor = Hairline,
                        disabledBorderColor = Hairline,
                        focusedLabelColor = Pine,
                        unfocusedLabelColor = Muted,
                        disabledLabelColor = Muted,
                    ),
                )
                Spacer(Modifier.width(10.dp))
                PillButton(
                    text = "Redeem",
                    onClick = onRedeem,
                    enabled = canUseCredits && enabled,
                    loading = redeeming,
                )
            }

            if (canUseCredits) {
                Spacer(Modifier.height(8.dp))
                Text(
                    text = "Spend up to ${formatRupees(minOf(balancePaise, product.price_paise).toLong())} in credits on this item.",
                    fontSize = 11.5.sp,
                    lineHeight = 16.sp,
                    color = Muted,
                )
            } else {
                Spacer(Modifier.height(8.dp))
                Text(
                    text = "Redeeming opens once you have credits at this brand.",
                    fontSize = 11.5.sp,
                    lineHeight = 16.sp,
                    color = Muted,
                )
            }
        }
    }
}

@Composable
private fun BannerCard(banner: ShopBanner, modifier: Modifier = Modifier) {
    val success = banner is ShopBanner.Success
    val message = when (banner) {
        is ShopBanner.Success -> banner.message
        is ShopBanner.Error -> banner.message
    }

    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(18.dp),
        color = if (success) PineSoft else DangerSoft,
        border = BorderStroke(
            1.dp,
            if (success) Pine.copy(alpha = 0.18f) else Danger.copy(alpha = 0.22f),
        ),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.Top,
        ) {
            Box(
                modifier = Modifier
                    .padding(top = 5.dp)
                    .size(8.dp)
                    .clip(CircleShape)
                    .background(if (success) Pine else Danger),
            )
            Spacer(Modifier.width(10.dp))
            Text(
                text = message,
                fontSize = 13.5.sp,
                lineHeight = 19.sp,
                fontWeight = FontWeight.Medium,
                color = if (success) Pine else Danger,
            )
        }
    }
}
