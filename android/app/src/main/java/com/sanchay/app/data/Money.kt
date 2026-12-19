package com.sanchay.app.data

import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.abs

private val inputPattern = Regex("""^\d{1,9}(\.\d{1,2})?$""")
private val dateFormatter: DateTimeFormatter =
    DateTimeFormatter.ofPattern("d MMM yyyy", Locale.ENGLISH).withZone(ZoneId.systemDefault())

/**
 * Formats paise as Indian rupees with grouping, e.g. 12345678 -> "₹1,23,456.78".
 */
fun formatRupees(paise: Long): String {
    val negative = paise < 0
    val absolute = abs(paise)
    val whole = groupIndian((absolute / 100).toString())
    val fraction = (absolute % 100).toString().padStart(2, '0')
    val sign = if (negative) "-" else ""
    return "$sign₹$whole.$fraction"
}

/**
 * Formats a signed ledger amount, adding a leading "+" for credits.
 */
fun formatSignedRupees(paise: Long): String = when {
    paise > 0 -> "+${formatRupees(paise)}"
    paise < 0 -> formatRupees(paise)
    else -> formatRupees(0)
}

/**
 * Parses a rupee input such as "25" or "25.50" into paise.
 * Returns null for negatives, more than two decimals, or any other stray characters.
 */
fun parseRupeesToPaise(input: String): Int? {
    val text = input.trim()
    if (!inputPattern.matches(text)) return null
    val parts = text.split(".")
    val rupees = parts[0].toLongOrNull() ?: return null
    val paise = if (parts.size == 2) parts[1].padEnd(2, '0').toLongOrNull() ?: return null else 0L
    val total = rupees * 100 + paise
    if (total > Int.MAX_VALUE) return null
    return total.toInt()
}

/**
 * Plain editable rupee text without symbol or grouping, e.g. 5400 -> "54.00".
 */
fun rupeesInput(paise: Int): String {
    val safe = if (paise < 0) 0 else paise
    return "${safe / 100}.${(safe % 100).toString().padStart(2, '0')}"
}

/**
 * Turns an ISO-8601 UTC timestamp into a short readable date, e.g. "18 Dec 2026".
 */
fun formatDateLabel(isoTimestamp: String): String {
    if (isoTimestamp.isBlank()) return ""
    return try {
        dateFormatter.format(Instant.parse(isoTimestamp))
    } catch (e: Exception) {
        ""
    }
}

private fun groupIndian(digits: String): String {
    if (digits.length <= 3) return digits
    val lastThree = digits.takeLast(3)
    var rest = digits.dropLast(3)
    val groups = mutableListOf<String>()
    while (rest.length > 2) {
        groups.add(0, rest.takeLast(2))
        rest = rest.dropLast(2)
    }
    if (rest.isNotEmpty()) groups.add(0, rest)
    return (groups + lastThree).joinToString(",")
}
