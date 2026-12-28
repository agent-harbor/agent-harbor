// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

plugins {
    kotlin("jvm")
}

kotlin {
    jvmToolchain(17)
}

dependencies {
    // Ed25519 for the sealed endpoint key on every Android version (BcEd25519.kt).
    // Pinned by hash in gradle/verification-metadata.xml; licence in THIRD-PARTY.md.
    implementation("org.bouncycastle:bcprov-jdk18on:1.87")
    testImplementation(kotlin("test"))
}

tasks.test {
    useJUnitPlatform()
}
