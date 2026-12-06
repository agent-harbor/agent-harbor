// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The Android terminal app (specs/Phone-PWA.md § The Terminal App; plan
// milestones/2026-11-27-Agent-Harbor-Phone.milestones.org, PHN-T1).
// `core`: the terminal's decisions in plain Kotlin, unit-tested on the JVM.
// `app`: the Android layer that applies them (Device Owner, Home, Lock Task,
// the microphone foreground service).

pluginManagement {
    repositories {
        gradlePluginPortal()
        mavenCentral()
        google()
    }
}

dependencyResolutionManagement {
    repositories {
        mavenCentral()
        google()
    }
}

rootProject.name = "agent-harbor-terminal"
include(":core")
include(":app")
