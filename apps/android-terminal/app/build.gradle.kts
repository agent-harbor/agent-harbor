// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

plugins {
    id("com.android.application")
    kotlin("android")
}

android {
    namespace = "com.agentharbor.terminal"
    compileSdk = 34

    defaultConfig {
        applicationId = "com.agentharbor.terminal"
        // Android 9: the lock-task features and DISALLOW_SYSTEM_ERROR_DIALOGS
        // the terminal relies on (specs/Phone-PWA.md § The Terminal App).
        minSdk = 28
        targetSdk = 34
        versionCode = 1
        versionName = "0.1.0"
    }

    // The licences of the third-party code the app ships (THIRD-PARTY.md), in the APK's assets.
    sourceSets {
        getByName("main") {
            assets.srcDir(rootProject.file("third-party-licences"))
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    jvmToolchain(17)
}

dependencies {
    implementation(project(":core"))
}
