package org.thematrix.app

import android.animation.ValueAnimator
import android.graphics.Paint
import android.graphics.Typeface
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay

@Composable
internal fun MatrixSplash(disconnect: (() -> Unit)? = null) {
    val ink = Color(0xFF020B08)
    val paint = remember { Paint(Paint.ANTI_ALIAS_FLAG).apply { typeface = Typeface.MONOSPACE } }
    val glyphs = remember { "01ABCDEF/<>+=:アイウエカキクサシツナネミリ".map { it.toString() } }
    var tick by remember { mutableIntStateOf(0) }
    LaunchedEffect(Unit) {
        while (ValueAnimator.areAnimatorsEnabled()) {
            delay(80)
            tick++
        }
    }
    Box(Modifier.fillMaxSize().background(ink), contentAlignment = Alignment.Center) {
        Canvas(Modifier.fillMaxSize()) {
            val cell = 18.dp.toPx()
            paint.textSize = cell * .78f
            val canvas = drawContext.canvas.nativeCanvas
            val rows = (size.height / cell).toInt() + 14
            for (x in 0..(size.width / cell).toInt()) {
                val head = (x * 37 + x * x * 7 + tick / (1 + x % 3)) % rows
                for (trail in 0..12) {
                    val y = head - trail
                    if (y < 0 || y * cell > size.height + cell) continue
                    paint.color = if (trail == 0) 0xFFACFFDE.toInt()
                        else android.graphics.Color.argb(200 - trail * 15, 24, 230, 126)
                    val glyph = glyphs[(x * 17 + y * 31 + tick / 5) % glyphs.size]
                    canvas.drawText(glyph, x * cell, y * cell, paint)
                }
            }
            drawRect(Brush.verticalGradient(0f to Color.Transparent, .38f to ink,
                .62f to ink, 1f to Color.Transparent))
        }
        Column(Modifier.safeDrawingPadding(), horizontalAlignment = Alignment.CenterHorizontally) {
            Text("TheMatrix", color = Color(0xFFACFFDE), fontFamily = FontFamily.Monospace,
                fontSize = 32.sp, letterSpacing = 3.sp)
            Spacer(Modifier.height(12.dp))
            Text(if (disconnect == null) "Loading…" else "Connecting…", color = Color(0xFF65EAC3))
            if (disconnect != null) {
                Spacer(Modifier.height(16.dp))
                OutlinedButton(onClick = disconnect) { Text("Disconnect") }
            }
        }
    }
}
