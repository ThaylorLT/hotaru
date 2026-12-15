plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "app.hotaru"
    compileSdk = 35

    defaultConfig {
        applicationId = "app.hotaru"
        minSdk = 29 // Android 10: other apps' sound can be shared from here on
        targetSdk = 35
        // the release's tag (CI passes them), so the phone shows the same version as the desktop
        versionCode = (project.findProperty("hotaruCode") as String?)?.toInt() ?: 1
        versionName = (project.findProperty("hotaruVersion") as String?) ?: "0.0.0-dev"
        // 64-bit ARM phones (every phone of the last several years): a smaller download, WebRTC is most of it
        ndk { abiFilters += listOf("arm64-v8a") }
    }

    signingConfigs {
        // CI signs with a key from secrets (HOTARU_KEYSTORE…); without one, the debug key
        create("release") {
            val store = System.getenv("HOTARU_KEYSTORE")
            if (store != null) {
                storeFile = file(store)
                storePassword = System.getenv("HOTARU_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("HOTARU_KEY_ALIAS")
                keyPassword = System.getenv("HOTARU_KEY_PASSWORD")
            }
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = if (System.getenv("HOTARU_KEYSTORE") != null) signingConfigs.getByName("release") else signingConfigs.getByName("debug")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    // WebRTC's library compressed in the APK: about half the download
    packaging {
        jniLibs { useLegacyPackaging = true }
    }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-core")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation("io.getstream:stream-webrtc-android:1.3.10")
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303")
}
