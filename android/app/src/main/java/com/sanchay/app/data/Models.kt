package com.sanchay.app.data

import kotlinx.serialization.Serializable

@Serializable
data class RegisterRequest(
    val name: String,
    val email: String,
    val password: String,
)

@Serializable
data class LoginRequest(
    val email: String,
    val password: String,
)

@Serializable
data class Customer(
    val id: Int,
    val name: String,
    val email: String,
)

@Serializable
data class AuthResponse(
    val token: String,
    val customer: Customer,
)

@Serializable
data class WalletActivity(
    val id: Int,
    val kind: String,
    val amount_paise: Int,
    val reason: String = "",
    val created_at: String = "",
)

@Serializable
data class WalletEntry(
    val brand_id: Int,
    val brand_name: String,
    val slug: String = "",
    val balance_paise: Int,
    val recent: List<WalletActivity> = emptyList(),
)

@Serializable
data class WalletResponse(
    val wallet: List<WalletEntry> = emptyList(),
)

@Serializable
data class BrandSummary(
    val id: Int,
    val name: String,
    val slug: String = "",
    val product_count: Int = 0,
    val balance_paise: Int = 0,
)

@Serializable
data class BrandsResponse(
    val brands: List<BrandSummary> = emptyList(),
)

@Serializable
data class BrandInfo(
    val id: Int,
    val name: String,
    val slug: String = "",
)

@Serializable
data class Product(
    val id: Int,
    val name: String,
    val price_paise: Int,
)

@Serializable
data class BrandDetailResponse(
    val brand: BrandInfo,
    val balance_paise: Int = 0,
    val products: List<Product> = emptyList(),
)

@Serializable
data class RedeemRequest(
    val brand_id: Int,
    val product_id: Int,
    val credits_paise: Int,
)

@Serializable
data class RedeemResponse(
    val purchase_id: Int,
    val product_name: String,
    val spent_paise: Int,
    val earned_paise: Int,
    val cash_paise: Int,
    val balance_paise: Int,
)

@Serializable
data class ApiError(
    val error: String = "",
    val message: String = "",
)
