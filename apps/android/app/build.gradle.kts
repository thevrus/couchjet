plugins {
    id("com.android.application")
    // No org.jetbrains.kotlin.android: AGP 9 has Kotlin built in.
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "dev.couchjet.android"
    // The NDK the Rust library is built with; AGP also strips the debug sections with it.
    ndkVersion = "27.1.12297006"
    // Compose 1.13 needs 37.1 (AGP downloads it on first build).
    compileSdk { version = release(37) { minorApiLevel = 1 } }

    defaultConfig {
        applicationId = "dev.couchjet.android"
        minSdk = 30
        targetSdk = 35
        // The release workflow passes the tag's version; a build of your own stays 0.1 (code 1).
        versionCode = (findProperty("couchjet.versionCode") as String?)?.toInt() ?: 1
        versionName = findProperty("couchjet.versionName") as String? ?: "0.1"
        ndk { abiFilters += "arm64-v8a" }
        // owner/name of the GitHub repo whose releases update the app (Updates.kt). Empty, as in a
        // build of your own, turns update checks off.
        buildConfigField("String", "UPDATE_REPO", "\"${findProperty("couchjet.updateRepo") ?: ""}\"")
        // The anonymous install count's PostHog project key (Count.kt), the same public key the website
        // uses. Pass -Pcouchjet.posthogKey= (empty) and the app never sends it.
        val posthogKey = providers.gradleProperty("couchjet.posthogKey").orElse("phc_q3kVP55EgjUn6iGtC2nXcvHVZkPQSMyj5WZ5LdUeFiWY").get().filter { it.isLetterOrDigit() || it == '_' }
        buildConfigField("String", "POSTHOG_KEY", "\"$posthogKey\"")
    }

    // Release signing from the environment (the release workflow's secrets). Every update must be
    // signed with this same key, or Android refuses it; without the variables, release builds are
    // unsigned and can't be installed.
    val keystore = System.getenv("COUCHJET_KEYSTORE")
    signingConfigs {
        if (keystore != null) create("release") {
            storeFile = file(keystore)
            storePassword = System.getenv("COUCHJET_KEYSTORE_PASSWORD")
            keyAlias = System.getenv("COUCHJET_KEY_ALIAS")
            keyPassword = System.getenv("COUCHJET_KEY_PASSWORD")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            if (keystore != null) signingConfig = signingConfigs.getByName("release")
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    sourceSets.getByName("main") {
        // Written by scripts/build-rust.sh.
        jniLibs.directories.add("build/rustJniLibs")
        kotlin.directories.add("build/generated/uniffi")
        // licenses.json, written by tools/licenses/gen.py and shared with the Apple apps.
        assets.directories.add("../../licenses")
    }
}

// Builds librp_ffi.so and the Kotlin bindings before anything that reads them. Release Rust
// whenever a release variant is in this build's task graph (also `assemble`, `build`, `aR`).
val buildRust = tasks.register<Exec>("buildRust") {
    val script = rootProject.file("scripts/build-rust.sh")
    val ndk = androidComponents.sdkComponents.ndkDirectory
    doFirst {
        environment("ANDROID_NDK_HOME", ndk.get().asFile.absolutePath)
        val release = gradle.taskGraph.allTasks.any { it.name.contains("Release") }
        commandLine("sh", script.absolutePath, if (release) "release" else "debug")
    }
    // cargo decides what is stale; Gradle can only ask it every time.
    outputs.upToDateWhen { false }
}
tasks.named("preBuild") { dependsOn(buildRust) }

dependencies {
    implementation(platform("androidx.compose:compose-bom:2026.11.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.activity:activity-compose:1.12.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.10.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
    // The @aar carries libjnidispatch.so; the plain jar would crash at runtime.
    implementation("net.java.dev.jna:jna:5.19.1@aar")
    // The Kotlin half of rustls-platform-verifier (rp-psn's certificate checks). Its version must be
    // the rustls-platform-verifier-android crate's, or verification crashes at runtime.
    val rustlsAndroid = Regex("name = \"rustls-platform-verifier-android\"\\s+version = \"([^\"]+)\"")
        .find(rootProject.file("../../Cargo.lock").readText())!!.groupValues[1]
    implementation("org.rustls:rustls-platform-verifier:$rustlsAndroid")
    testImplementation("junit:junit:4.13.2")
}
