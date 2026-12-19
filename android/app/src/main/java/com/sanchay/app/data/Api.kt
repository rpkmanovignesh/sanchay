package com.sanchay.app.data

import android.content.Context
import com.sanchay.app.BuildConfig
import kotlinx.coroutines.CancellationException
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.logging.HttpLoggingInterceptor
import retrofit2.HttpException
import retrofit2.Retrofit
import retrofit2.converter.kotlinx.serialization.asConverterFactory
import retrofit2.http.Body
import retrofit2.http.GET
import retrofit2.http.POST
import retrofit2.http.Path
import java.io.IOException
import java.util.concurrent.TimeUnit

interface SanchayService {
    @POST("api/v1/auth/register")
    suspend fun register(@Body body: RegisterRequest): AuthResponse

    @POST("api/v1/auth/login")
    suspend fun login(@Body body: LoginRequest): AuthResponse

    @GET("api/v1/wallet")
    suspend fun wallet(): WalletResponse

    @GET("api/v1/brands")
    suspend fun brands(): BrandsResponse

    @GET("api/v1/brands/{id}")
    suspend fun brand(@Path("id") id: Int): BrandDetailResponse

    @POST("api/v1/redeem")
    suspend fun redeem(@Body body: RedeemRequest): RedeemResponse
}

private val json = Json {
    ignoreUnknownKeys = true
    coerceInputValues = true
}

sealed interface ApiResult<out T> {
    data class Success<T>(val value: T) : ApiResult<T>
    data class Failure(val message: String) : ApiResult<Nothing>
}

object SanchayApi {

    @Volatile
    private var cached: SanchayService? = null

    fun service(context: Context): SanchayService {
        return cached ?: synchronized(this) {
            cached ?: buildService(context).also { cached = it }
        }
    }

    private fun buildService(context: Context): SanchayService {
        val session = SessionStore(context)
        val logging = HttpLoggingInterceptor().apply {
            level = if (BuildConfig.DEBUG) {
                HttpLoggingInterceptor.Level.BASIC
            } else {
                HttpLoggingInterceptor.Level.NONE
            }
        }
        val client = OkHttpClient.Builder()
            .connectTimeout(15L, TimeUnit.SECONDS)
            .readTimeout(20L, TimeUnit.SECONDS)
            .writeTimeout(20L, TimeUnit.SECONDS)
            .addInterceptor(AuthInterceptor { session.token })
            .addInterceptor(logging)
            .build()

        val baseUrl = BuildConfig.API_BASE_URL.let { if (it.endsWith("/")) it else "$it/" }
        val retrofit = Retrofit.Builder()
            .baseUrl(baseUrl)
            .client(client)
            .addConverterFactory(json.asConverterFactory("application/json".toMediaType()))
            .build()
        return retrofit.create(SanchayService::class.java)
    }
}

suspend fun <T> apiCall(block: suspend () -> T): ApiResult<T> {
    return try {
        ApiResult.Success(block())
    } catch (e: CancellationException) {
        throw e
    } catch (e: HttpException) {
        ApiResult.Failure(readHttpError(e))
    } catch (e: IOException) {
        ApiResult.Failure("Couldn't reach Sanchay. Is the server running?")
    } catch (e: SerializationException) {
        ApiResult.Failure("Sanchay sent an unexpected response. Please try again.")
    } catch (e: Exception) {
        ApiResult.Failure(e.message?.takeIf { it.isNotBlank() } ?: "Something went wrong. Please try again.")
    }
}

private fun readHttpError(exception: HttpException): String {
    val raw = try {
        exception.response()?.errorBody()?.string()
    } catch (e: Exception) {
        null
    }
    if (!raw.isNullOrBlank()) {
        val parsed = try {
            json.decodeFromString(ApiError.serializer(), raw)
        } catch (e: Exception) {
            null
        }
        val message = parsed?.message
        if (!message.isNullOrBlank()) return message
    }
    return when (exception.code()) {
        401 -> "Invalid email or password."
        404 -> "We couldn't find what you were looking for."
        else -> "Sanchay couldn't complete that request (${exception.code()}). Please try again."
    }
}
