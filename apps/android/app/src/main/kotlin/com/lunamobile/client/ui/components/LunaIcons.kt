package com.lunamobile.client.ui.components

import androidx.compose.foundation.Canvas
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke

/**
 * Ícones vetoriais desenhados em `Canvas` para não depender de `material-icons-extended`.
 */
@Composable
fun PlayIcon(tint: Color, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier) {
        val path = Path().apply {
            moveTo(size.width * 0.22f, size.height * 0.14f)
            lineTo(size.width * 0.86f, size.height * 0.50f)
            lineTo(size.width * 0.22f, size.height * 0.86f)
            close()
        }
        drawPath(path = path, color = tint)
    }
}

@Composable
fun DesktopHostIcon(tint: Color, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier) {
        val stroke = Stroke(width = size.minDimension * 0.10f, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(
            color = tint,
            topLeft = Offset(size.width * 0.10f, size.height * 0.16f),
            size = Size(size.width * 0.80f, size.height * 0.54f),
            cornerRadius = CornerRadius(size.minDimension * 0.10f),
            style = stroke,
        )
        drawLine(
            color = tint,
            start = Offset(size.width * 0.50f, size.height * 0.70f),
            end = Offset(size.width * 0.50f, size.height * 0.86f),
            strokeWidth = stroke.width,
            cap = StrokeCap.Round,
        )
        drawLine(
            color = tint,
            start = Offset(size.width * 0.30f, size.height * 0.86f),
            end = Offset(size.width * 0.70f, size.height * 0.86f),
            strokeWidth = stroke.width,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun SlidersIcon(tint: Color, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier) {
        val w = size.width
        val h = size.height
        val stroke = w * 0.09f
        val rows = listOf(0.24f to 0.34f, 0.50f to 0.68f, 0.76f to 0.44f)
        rows.forEach { (yFrac, knobFrac) ->
            val y = h * yFrac
            drawLine(
                color = tint.copy(alpha = 0.7f),
                start = Offset(w * 0.12f, y),
                end = Offset(w * 0.88f, y),
                strokeWidth = stroke,
                cap = StrokeCap.Round,
            )
            drawCircle(
                color = tint,
                radius = h * 0.11f,
                center = Offset(w * knobFrac, y),
            )
        }
    }
}

@Composable
fun RefreshIcon(tint: Color, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier) {
        val stroke = Stroke(width = size.minDimension * 0.11f, cap = StrokeCap.Round)
        val inset = size.minDimension * 0.16f
        drawArc(
            color = tint,
            startAngle = -50f,
            sweepAngle = 290f,
            useCenter = false,
            topLeft = Offset(inset, inset),
            size = Size(size.width - inset * 2, size.height - inset * 2),
            style = stroke,
        )
        val tip = Offset(size.width * 0.78f, size.height * 0.28f)
        drawLine(
            color = tint,
            start = tip,
            end = Offset(tip.x - size.width * 0.20f, tip.y - size.height * 0.02f),
            strokeWidth = stroke.width,
            cap = StrokeCap.Round,
        )
        drawLine(
            color = tint,
            start = tip,
            end = Offset(tip.x + size.width * 0.01f, tip.y - size.height * 0.20f),
            strokeWidth = stroke.width,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun PlusIcon(tint: Color, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier) {
        val stroke = size.minDimension * 0.13f
        drawLine(
            color = tint,
            start = Offset(size.width * 0.5f, size.height * 0.16f),
            end = Offset(size.width * 0.5f, size.height * 0.84f),
            strokeWidth = stroke,
            cap = StrokeCap.Round,
        )
        drawLine(
            color = tint,
            start = Offset(size.width * 0.16f, size.height * 0.5f),
            end = Offset(size.width * 0.84f, size.height * 0.5f),
            strokeWidth = stroke,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
fun ShieldLockIcon(tint: Color, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier) {
        val w = size.width
        val h = size.height
        val stroke = Stroke(width = size.minDimension * 0.10f, join = StrokeJoin.Round, cap = StrokeCap.Round)
        val path = Path().apply {
            moveTo(w * 0.5f, h * 0.10f)
            lineTo(w * 0.86f, h * 0.24f)
            lineTo(w * 0.82f, h * 0.58f)
            quadraticTo(w * 0.72f, h * 0.82f, w * 0.5f, h * 0.92f)
            quadraticTo(w * 0.28f, h * 0.82f, w * 0.18f, h * 0.58f)
            lineTo(w * 0.14f, h * 0.24f)
            close()
        }
        drawPath(path = path, color = tint, style = stroke)
        drawLine(
            color = tint,
            start = Offset(w * 0.36f, h * 0.50f),
            end = Offset(w * 0.46f, h * 0.62f),
            strokeWidth = stroke.width,
            cap = StrokeCap.Round,
        )
        drawLine(
            color = tint,
            start = Offset(w * 0.46f, h * 0.62f),
            end = Offset(w * 0.67f, h * 0.38f),
            strokeWidth = stroke.width,
            cap = StrokeCap.Round,
        )
    }
}
