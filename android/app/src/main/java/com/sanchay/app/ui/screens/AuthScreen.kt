package com.sanchay.app.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.sanchay.app.data.ApiResult
import com.sanchay.app.data.LoginRequest
import com.sanchay.app.data.RegisterRequest
import com.sanchay.app.data.SanchayApi
import com.sanchay.app.data.SessionStore
import com.sanchay.app.data.apiCall
import com.sanchay.app.ui.components.PillButton
import com.sanchay.app.ui.components.Wordmark
import com.sanchay.app.ui.theme.CardSurface
import com.sanchay.app.ui.theme.Danger
import com.sanchay.app.ui.theme.DangerSoft
import com.sanchay.app.ui.theme.Hairline
import com.sanchay.app.ui.theme.Ink
import com.sanchay.app.ui.theme.Muted
import com.sanchay.app.ui.theme.Paper
import com.sanchay.app.ui.theme.Pine
import com.sanchay.app.ui.theme.SoftNeutral
import kotlinx.coroutines.launch

@Composable
fun AuthScreen(onAuthenticated: () -> Unit) {
    val context = LocalContext.current
    val session = remember(context) { SessionStore(context) }
    val api = remember(context) { SanchayApi.service(context) }
    val scope = rememberCoroutineScope()

    var isRegister by rememberSaveable { mutableStateOf(false) }
    var name by rememberSaveable { mutableStateOf("") }
    var email by rememberSaveable { mutableStateOf("") }
    var password by rememberSaveable { mutableStateOf("") }
    var showPassword by rememberSaveable { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    var loading by remember { mutableStateOf(false) }

    fun submit() {
        if (loading) return
        val trimmedName = name.trim()
        val trimmedEmail = email.trim()
        when {
            isRegister && trimmedName.isEmpty() -> {
                error = "Please tell us your name."
                return
            }
            trimmedEmail.isEmpty() || !trimmedEmail.contains("@") -> {
                error = "Enter a valid email address."
                return
            }
            password.isEmpty() -> {
                error = "Enter your password."
                return
            }
            isRegister && password.length < 8 -> {
                error = "Use at least 8 characters for your password."
                return
            }
        }

        scope.launch {
            loading = true
            error = null
            val result = apiCall {
                if (isRegister) {
                    api.register(RegisterRequest(name = trimmedName, email = trimmedEmail, password = password))
                } else {
                    api.login(LoginRequest(email = trimmedEmail, password = password))
                }
            }
            loading = false
            when (result) {
                is ApiResult.Success -> {
                    val auth = result.value
                    session.save(auth.token, auth.customer.name, auth.customer.email)
                    onAuthenticated()
                }
                is ApiResult.Failure -> error = result.message
            }
        }
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Paper)
            .windowInsetsPadding(WindowInsets.safeDrawing)
            .imePadding(),
    ) {
        Column(
            modifier = Modifier
                .align(Alignment.Center)
                .widthIn(max = 460.dp)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 28.dp, vertical = 24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Spacer(Modifier.height(8.dp))
            Wordmark(markSize = 40.dp, textSize = 36.sp)
            Spacer(Modifier.height(12.dp))
            Text(
                text = "The loyalty wallet for the brands you love.",
                fontFamily = FontFamily.Serif,
                fontSize = 15.sp,
                lineHeight = 22.sp,
                color = Muted,
                textAlign = TextAlign.Center,
            )
            Spacer(Modifier.height(34.dp))

            ModeToggle(
                isRegister = isRegister,
                onSelect = { register ->
                    if (register != isRegister) {
                        isRegister = register
                        error = null
                    }
                },
            )
            Spacer(Modifier.height(22.dp))

            if (isRegister) {
                AuthField(
                    value = name,
                    onValueChange = {
                        name = it
                        error = null
                    },
                    label = "Full name",
                    placeholder = "Meera Nair",
                    enabled = !loading,
                    keyboardType = KeyboardType.Text,
                    imeAction = ImeAction.Next,
                    modifier = Modifier.fillMaxWidth(),
                )
                Spacer(Modifier.height(12.dp))
            }

            AuthField(
                value = email,
                onValueChange = {
                    email = it
                    error = null
                },
                label = "Email",
                placeholder = "you@example.com",
                enabled = !loading,
                keyboardType = KeyboardType.Email,
                imeAction = ImeAction.Next,
                modifier = Modifier.fillMaxWidth(),
            )
            Spacer(Modifier.height(12.dp))

            AuthField(
                value = password,
                onValueChange = {
                    password = it
                    error = null
                },
                label = "Password",
                placeholder = "At least 8 characters",
                enabled = !loading,
                keyboardType = KeyboardType.Password,
                imeAction = ImeAction.Done,
                onDone = { submit() },
                modifier = Modifier.fillMaxWidth(),
                visualTransformation = if (showPassword) {
                    VisualTransformation.None
                } else {
                    PasswordVisualTransformation()
                },
                trailingIcon = {
                    IconButton(onClick = { showPassword = !showPassword }) {
                        Icon(
                            imageVector = if (showPassword) Icons.Filled.VisibilityOff else Icons.Filled.Visibility,
                            contentDescription = if (showPassword) "Hide password" else "Show password",
                            tint = Muted,
                        )
                    }
                },
            )

            val errorMessage = error
            if (errorMessage != null) {
                Spacer(Modifier.height(14.dp))
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                    color = DangerSoft,
                ) {
                    Text(
                        text = errorMessage,
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                        fontSize = 13.sp,
                        lineHeight = 18.sp,
                        fontWeight = FontWeight.Medium,
                        color = Danger,
                    )
                }
            }

            Spacer(Modifier.height(22.dp))
            PillButton(
                text = if (isRegister) "Create account" else "Log in",
                onClick = { submit() },
                modifier = Modifier.fillMaxWidth(),
                enabled = !loading,
                loading = loading,
            )
            Spacer(Modifier.height(16.dp))
            Text(
                text = "Demo: meera@example.com / demo1234",
                modifier = Modifier
                    .clip(RoundedCornerShape(50))
                    .clickable(enabled = !loading) {
                        isRegister = false
                        email = "meera@example.com"
                        password = "demo1234"
                        error = null
                    }
                    .padding(horizontal = 12.dp, vertical = 6.dp),
                fontSize = 12.sp,
                color = Muted.copy(alpha = 0.85f),
                textAlign = TextAlign.Center,
            )
        }
    }
}

@Composable
private fun ModeToggle(isRegister: Boolean, onSelect: (Boolean) -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(50))
            .background(SoftNeutral)
            .padding(4.dp),
    ) {
        ModeTab(
            label = "Log in",
            selected = !isRegister,
            onClick = { onSelect(false) },
            modifier = Modifier.weight(1f),
        )
        ModeTab(
            label = "Create account",
            selected = isRegister,
            onClick = { onSelect(true) },
            modifier = Modifier.weight(1f),
        )
    }
}

@Composable
private fun ModeTab(
    label: String,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier = modifier
            .clip(RoundedCornerShape(50))
            .background(if (selected) CardSurface else Color.Transparent)
            .clickable(onClick = onClick)
            .padding(vertical = 10.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            fontSize = 13.5.sp,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
            color = if (selected) Pine else Muted,
        )
    }
}

@Composable
private fun AuthField(
    value: String,
    onValueChange: (String) -> Unit,
    label: String,
    placeholder: String,
    enabled: Boolean,
    modifier: Modifier = Modifier,
    keyboardType: KeyboardType = KeyboardType.Text,
    imeAction: ImeAction = ImeAction.Next,
    onDone: (() -> Unit)? = null,
    visualTransformation: VisualTransformation = VisualTransformation.None,
    trailingIcon: (@Composable () -> Unit)? = null,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier,
        enabled = enabled,
        singleLine = true,
        label = { Text(label) },
        placeholder = { Text(placeholder, color = Muted.copy(alpha = 0.7f)) },
        textStyle = TextStyle(
            fontFamily = FontFamily.SansSerif,
            fontSize = 15.sp,
            fontWeight = FontWeight.Medium,
            color = Ink,
        ),
        visualTransformation = visualTransformation,
        trailingIcon = trailingIcon,
        keyboardOptions = KeyboardOptions(keyboardType = keyboardType, imeAction = imeAction),
        keyboardActions = KeyboardActions(onDone = { onDone?.invoke() }),
        shape = RoundedCornerShape(16.dp),
        colors = OutlinedTextFieldDefaults.colors(
            focusedTextColor = Ink,
            unfocusedTextColor = Ink,
            disabledTextColor = Muted,
            focusedContainerColor = CardSurface,
            unfocusedContainerColor = CardSurface,
            disabledContainerColor = CardSurface,
            cursorColor = Pine,
            focusedBorderColor = Pine,
            unfocusedBorderColor = Hairline,
            disabledBorderColor = Hairline,
            focusedLabelColor = Pine,
            unfocusedLabelColor = Muted,
            disabledLabelColor = Muted,
            focusedPlaceholderColor = Muted.copy(alpha = 0.7f),
            unfocusedPlaceholderColor = Muted.copy(alpha = 0.7f),
        ),
    )
}
