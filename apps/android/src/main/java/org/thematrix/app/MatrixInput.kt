package org.thematrix.app

import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.PressInteraction
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation

@Composable
internal fun MatrixInput(
    label: String,
    value: String,
    onChange: (String) -> Unit,
    type: KeyboardType = KeyboardType.Text,
    action: ImeAction = ImeAction.Done,
    requester: FocusRequester? = null,
    next: FocusRequester? = null,
    lines: Int = 1,
    submit: (() -> Unit)? = null
) {
    val keyboard = LocalSoftwareKeyboardController.current
    val focus = LocalFocusManager.current
    val interactions = remember { MutableInteractionSource() }
    var focused by remember { mutableStateOf(false) }

    // Wait for the new editor's input connection. Back can hide the IME
    // without changing focus, so also handle a subsequent tap in that editor.
    LaunchedEffect(focused, keyboard) {
        if (!focused) return@LaunchedEffect
        withFrameNanos { }
        if (focused) keyboard?.show()
        interactions.interactions.collect { event ->
            if (focused && event is PressInteraction.Release) keyboard?.show()
        }
    }

    fun finish() {
        keyboard?.hide()
        focus.clearFocus()
    }

    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        modifier = Modifier.fillMaxWidth().testTag(label)
            .then(if (requester == null) Modifier else Modifier.focusRequester(requester))
            .onFocusChanged { focused = it.isFocused },
        label = { Text(label) },
        interactionSource = interactions,
        singleLine = lines == 1,
        maxLines = lines,
        visualTransformation = if (type == KeyboardType.Password) PasswordVisualTransformation()
            else VisualTransformation.None,
        keyboardOptions = KeyboardOptions(
            keyboardType = type,
            autoCorrectEnabled = lines > 1,
            showKeyboardOnFocus = true,
            imeAction = action
        ),
        keyboardActions = KeyboardActions(
            onNext = { next?.requestFocus() },
            onGo = { submit?.invoke() },
            onSend = { submit?.invoke() },
            onSearch = { finish() },
            onDone = { finish() }
        )
    )
}
