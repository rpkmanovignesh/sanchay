# Sanchay — Android Customer App

Sanchay is a brand-locked loyalty wallet. Customers earn credits with a brand and can only spend those credits at the same brand, so every balance, activity list and redemption is shown per brand — there is no cross-brand total anywhere in the app.

This is the native Android client, built with Kotlin and Jetpack Compose (Material 3, light theme only).

## What's inside

- **Log in / Create account** — email and password, with the demo account hinted on screen.
- **Wallet** — one card per brand with a ledger balance in Indian rupees (₹1,23,456.78) and up to four recent entries (earned, win-back, spent, expired, adjusted).
- **Explore** — every brand on Sanchay with its product count and your credit balance at that brand.
- **Shop** — a brand's products; choose how many credits to use on a product and redeem. The result banner confirms credits spent, cash paid by card and credits earned back.
- **Logout** — the icon in the top-right corner of the Wallet, Explore and Shop headers clears the local session.

## Requirements

- Android Studio Ladybug (2024.2) or newer
- JDK 17 (bundled with Android Studio or set as `JAVA_HOME`)
- Android SDK Platform 35 (`compileSdk 35`, `minSdk 26`)
- A running Sanchay backend (see below)

The Gradle wrapper (Gradle 8.9), Android Gradle Plugin 8.7.3 and Kotlin 2.0.21 are pinned in the project, so no separate Gradle install is needed.

## Pointing the app at the backend

The base URL is a `buildConfigField` in `app/build.gradle.kts`:

```kotlin
defaultConfig {
    buildConfigField("String", "API_BASE_URL", "\"http://10.0.2.2:8080/\"")
}
```

The default `http://10.0.2.2:8080/` reaches port 8080 on the host machine from the Android emulator. The URL must end with `/`.

### Physical device

Either:

1. **LAN IP** — find your computer's LAN address (for example `192.168.1.20`) and change the field to:
   ```kotlin
   buildConfigField("String", "API_BASE_URL", "\"http://192.168.1.20:8080/\"")
   ```
   Make sure the phone and computer are on the same network and the backend listens on `0.0.0.0:8080`.

2. **USB port forwarding** — keep the default URL pattern but forward the port over USB:
   ```bash
   adb reverse tcp:8080 tcp:8080
   ```
   Then set the field to:
   ```kotlin
   buildConfigField("String", "API_BASE_URL", "\"http://127.0.0.1:8080/\"")
   ```
   Re-run `adb reverse` after reconnecting the device.

The manifest allows cleartext HTTP (`android:usesCleartextTraffic="true"`) for local development. If you point the app at an HTTPS backend, no change is needed.

## Build and run

From this `android/` directory:

```bash
./gradlew :app:assembleDebug
```

The debug APK is written to `app/build/outputs/apk/debug/app-debug.apk`.

To install it on a connected emulator or device:

```bash
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

Or open the `android/` folder in Android Studio and press **Run**.

## Demo account

After the backend is running with its seed data:

- Email: `meera@example.com`
- Password: `demo1234`

Tapping the demo hint on the login screen fills these in. New accounts can also be created from the **Create account** tab.

## Continuous integration

CI on x86_64 runners builds the debug APK with the Gradle wrapper and publishes it as a downloadable artifact (`app-debug.apk`). No local Android SDK is required to produce it if you run the Gradle task on a machine with the SDK installed or through CI.

## Project layout

```
android/
├── app/
│   ├── build.gradle.kts
│   ├── proguard-rules.pro
│   └── src/main/
│       ├── AndroidManifest.xml
│       ├── java/com/sanchay/app/
│       │   ├── MainActivity.kt
│       │   ├── data/          # Retrofit service, models, session, money formatting
│       │   └── ui/
│       │       ├── AppRoot.kt        # navigation graph
│       │       ├── MainScaffold.kt   # bottom tabs + greeting
│       │       ├── components/       # shared design pieces
│       │       ├── screens/          # Auth, Wallet, Explore, Shop
│       │       └── theme/            # colors, type, shapes
│       └── res/               # theme, adaptive icon, strings
├── gradle/wrapper/            # Gradle 8.9 wrapper
├── build.gradle.kts
├── settings.gradle.kts
└── gradle.properties
```
