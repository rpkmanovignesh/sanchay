package com.sanchay.app.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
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
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Logout
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.sanchay.app.data.formatRupees
import com.sanchay.app.ui.theme.CardSurface
import com.sanchay.app.ui.theme.Hairline
import com.sanchay.app.ui.theme.Ink
import com.sanchay.app.ui.theme.Marigold
import com.sanchay.app.ui.theme.MarigoldSoft
import com.sanchay.app.ui.theme.Muted
import com.sanchay.app.ui.theme.Pine
import com.sanchay.app.ui.theme.PineSoft
import com.sanchay.app.ui.theme.SoftNeutral

/**
 * The Sanchay mark: a pine-outlined circle overlapping a solid marigold one.
 */
@Composable
fun SanchayMark(modifier: Modifier = Modifier, size: Dp = 32.dp) {
    Canvas(modifier = modifier.size(size)) {
        val canvasSize = this.size
        val strokeWidth = canvasSize.minDimension * 0.085f
        val radius = canvasSize.minDimension * 0.28f
        val centerY = canvasSize.height / 2f
        val marigoldCenter = Offset(canvasSize.width * 0.63f, centerY)
        val pineCenter = Offset(canvasSize.width * 0.37f, centerY)

        drawCircle(color = Marigold, radius = radius, center = marigoldCenter)
        drawCircle(
            color = Pine,
            radius = radius,
            center = pineCenter,
            style = Stroke(width = strokeWidth),
        )
    }
}

@Composable
fun Wordmark(
    modifier: Modifier = Modifier,
    markSize: Dp = 34.dp,
    textSize: TextUnit = 28.sp,
) {
    Row(modifier = modifier, verticalAlignment = Alignment.CenterVertically) {
        SanchayMark(size = markSize)
        Spacer(Modifier.width(10.dp))
        Text(
            text = "Sanchay",
            fontFamily = FontFamily.Serif,
            fontWeight = FontWeight.Bold,
            fontSize = textSize,
            letterSpacing = (-0.3).sp,
            color = Ink,
        )
    }
}

@Composable
fun Overline(
    text: String,
    modifier: Modifier = Modifier,
    color: Color = Muted,
) {
    Text(
        text = text.uppercase(),
        modifier = modifier,
        fontFamily = FontFamily.SansSerif,
        fontWeight = FontWeight.SemiBold,
        fontSize = 11.sp,
        lineHeight = 14.sp,
        letterSpacing = 1.6.sp,
        color = color,
    )
}

@Composable
fun PillButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    loading: Boolean = false,
) {
    Button(
        onClick = onClick,
        enabled = enabled && !loading,
        modifier = modifier.height(50.dp),
        shape = RoundedCornerShape(50),
        colors = ButtonDefaults.buttonColors(
            containerColor = Pine,
            contentColor = Color.White,
            disabledContainerColor = if (loading) Pine.copy(alpha = 0.62f) else Color(0xFFE7E1D5),
            disabledContentColor = if (loading) Color.White else Color(0xFF8F887E),
        ),
        contentPadding = PaddingValues(horizontal = 22.dp, vertical = 0.dp),
        elevation = ButtonDefaults.buttonElevation(
            defaultElevation = 0.dp,
            pressedElevation = 0.dp,
            focusedElevation = 0.dp,
            hoveredElevation = 0.dp,
            disabledElevation = 0.dp,
        ),
    ) {
        if (loading) {
            CircularProgressIndicator(
                modifier = Modifier.size(18.dp),
                color = Color.White,
                strokeWidth = 2.dp,
            )
        } else {
            Text(
                text = text,
                fontSize = 14.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = 0.2.sp,
            )
        }
    }
}

@Composable
fun OutlinePillButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    OutlinedButton(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.height(46.dp),
        shape = RoundedCornerShape(50),
        border = BorderStroke(1.dp, if (enabled) Pine.copy(alpha = 0.35f) else Hairline),
        colors = ButtonDefaults.outlinedButtonColors(
            contentColor = Pine,
            disabledContentColor = Muted,
        ),
        contentPadding = PaddingValues(horizontal = 20.dp, vertical = 0.dp),
    ) {
        Text(
            text = text,
            fontSize = 13.5.sp,
            fontWeight = FontWeight.SemiBold,
            letterSpacing = 0.2.sp,
        )
    }
}

@Composable
fun CircleIconButton(
    icon: ImageVector,
    contentDescription: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        onClick = onClick,
        modifier = modifier.size(42.dp),
        shape = CircleShape,
        color = CardSurface,
        border = BorderStroke(1.dp, Hairline),
    ) {
        Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            Icon(
                imageVector = icon,
                contentDescription = contentDescription,
                tint = Ink,
                modifier = Modifier.size(19.dp),
            )
        }
    }
}

private val monogramTints = listOf(PineSoft, MarigoldSoft, Color(0xFFEFE9DD), Color(0xFFE9EEEA))

@Composable
fun MonogramTile(
    name: String,
    seed: Int,
    modifier: Modifier = Modifier,
    size: Dp = 48.dp,
) {
    val tint = monogramTints[((seed % monogramTints.size) + monogramTints.size) % monogramTints.size]
    val initial = name.trim().firstOrNull()?.uppercaseChar()?.toString() ?: "S"
    Box(
        modifier = modifier
            .size(size)
            .clip(RoundedCornerShape(size * 0.3f))
            .background(tint),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = initial,
            fontFamily = FontFamily.Serif,
            fontWeight = FontWeight.Bold,
            fontSize = (size.value * 0.44f).sp,
            color = Ink,
        )
    }
}

@Composable
fun BalanceChip(balancePaise: Int, modifier: Modifier = Modifier) {
    val hasCredits = balancePaise > 0
    Surface(
        modifier = modifier,
        shape = CircleShape,
        color = if (hasCredits) PineSoft else SoftNeutral,
    ) {
        Text(
            text = if (hasCredits) "${formatRupees(balancePaise.toLong())} credits" else "No credits yet",
            modifier = Modifier.padding(horizontal = 11.dp, vertical = 7.dp),
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            color = if (hasCredits) Pine else Muted,
        )
    }
}

@Composable
fun LoadingState(modifier: Modifier = Modifier) {
    Box(modifier = modifier, contentAlignment = Alignment.Center) {
        CircularProgressIndicator(
            modifier = Modifier.size(30.dp),
            color = Pine,
            strokeWidth = 2.5.dp,
        )
    }
}

@Composable
fun ErrorState(
    message: String,
    onRetry: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier.padding(horizontal = 36.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        SanchayMark(size = 42.dp)
        Spacer(Modifier.height(18.dp))
        Text(
            text = "Couldn't load this page",
            fontFamily = FontFamily.Serif,
            fontWeight = FontWeight.Bold,
            fontSize = 22.sp,
            color = Ink,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(8.dp))
        Text(
            text = message,
            fontSize = 14.sp,
            lineHeight = 21.sp,
            color = Muted,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(20.dp))
        OutlinePillButton(text = "Try again", onClick = onRetry)
    }
}

@Composable
fun ScreenHeader(
    overline: String,
    title: String,
    subtitle: String?,
    onLogout: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .padding(start = 20.dp, end = 16.dp, top = 14.dp, bottom = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Overline(overline)
            Spacer(Modifier.height(4.dp))
            Text(
                text = title,
                fontFamily = FontFamily.Serif,
                fontWeight = FontWeight.Bold,
                fontSize = 26.sp,
                lineHeight = 32.sp,
                letterSpacing = (-0.2).sp,
                color = Ink,
            )
            if (!subtitle.isNullOrBlank()) {
                Spacer(Modifier.height(4.dp))
                Text(
                    text = subtitle,
                    fontSize = 13.sp,
                    lineHeight = 18.sp,
                    color = Muted,
                )
            }
        }
        Spacer(Modifier.width(12.dp))
        CircleIconButton(
            icon = Icons.Filled.Logout,
            contentDescription = "Log out",
            onClick = onLogout,
        )
    }
}
