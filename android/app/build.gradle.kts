plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.sahand363.polnet"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.sahand363.polnet"
        minSdk = 24
        targetSdk = 35
        // CI sets PB_VERSION / PB_BUILD so the phone app and the Windows app
        // built from the same commit carry the same version.
        versionCode = (System.getenv("PB_BUILD") ?: "1").toInt()
        versionName = System.getenv("PB_VERSION")?.removePrefix("v") ?: "0.1.0-dev"
    }

    // Release signing: CI writes the keystore from the POLNET_KEYSTORE_B64
    // secret and points POLNET_KEYSTORE at it. Every build is then signed with
    // the same key, so the Windows app can update the phone app in place.
    // Without the secret (forks, local builds) it falls back to the debug key.
    val releaseKeystore = System.getenv("POLNET_KEYSTORE")?.let { file(it) }?.takeIf { it.exists() }
    signingConfigs {
        if (releaseKeystore != null) {
            create("release") {
                storeFile = releaseKeystore
                storeType = "pkcs12"
                storePassword = System.getenv("POLNET_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("POLNET_KEY_ALIAS") ?: "polnet"
                keyPassword = System.getenv("POLNET_KEYSTORE_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = if (releaseKeystore != null) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
    lint {
        checkReleaseBuilds = false
        abortOnError = false
    }
}
