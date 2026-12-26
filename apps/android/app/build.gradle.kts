// SPDX-License-Identifier: MPL-2.0
import org.gradle.api.DefaultTask
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.tasks.InputDirectory
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.jetbrains.kotlin.gradle.tasks.KotlinJvmCompile

// The Android Gradle plugin and its lint tool pull in versions of these libraries with known
// vulnerabilities. Remove an entry when the plugin itself requires a fixed version.
buildscript {
    dependencies {
        constraints {
            classpath("com.google.guava:guava:33.8.0-jre")
            classpath("org.apache.commons:commons-lang3:3.22.0")
            classpath("org.apache.httpcomponents:httpclient:4.5.14")
            classpath("org.bitbucket.b_c:jose4j:0.9.7")
            classpath("org.bouncycastle:bcpkix-jdk18on:1.87")
            classpath("org.bouncycastle:bcprov-jdk18on:1.87")
            classpath("org.jdom:jdom2:2.0.6.1")
            // The Compose plugin already selects this version. The entry keeps the older default
            // of the Android plugin, 2.2.10, out of the checksum file. Remove it with version 9.6.
            classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.5.0")
        }
    }
}

plugins {
    id("com.android.application") version "9.5.3"
    id("org.jetbrains.kotlin.plugin.compose") version "2.5.0"
}

val bundleCoreCv: Boolean =
    providers
        .gradleProperty("macrodocBundleCoreCv")
        .map { it.equals("true", ignoreCase = true) }
        .getOrElse(false)
val bundleCoreCvDir: String? =
    providers
        .environmentVariable("MACRODOC_BUNDLE_CORE_CV_DIR")
        .orElse(providers.gradleProperty("macrodocBundleCoreCvDir"))
        .orNull
val releaseKeystorePath: String? =
    providers.environmentVariable("MACRODOC_ANDROID_KEYSTORE").orNull?.takeIf { it.isNotBlank() }
val releaseKeystorePassword: String? =
    providers.environmentVariable("MACRODOC_ANDROID_KEYSTORE_PASSWORD").orNull
val releaseKeyAlias: String? = providers.environmentVariable("MACRODOC_ANDROID_KEY_ALIAS").orNull
val releaseKeyPassword: String? =
    providers.environmentVariable("MACRODOC_ANDROID_KEY_PASSWORD").orNull

android {
    namespace = "com.sealambda.macrodoc"
    compileSdk = 37
    // renovate: datasource=custom.android-build-tools depName=android-build-tools
    buildToolsVersion = "37.0.0"
    // renovate: datasource=custom.android-ndk-lts depName=android-ndk
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "com.sealambda.macrodoc"
        minSdk = 37
        targetSdk = 37
        versionCode = 10000
        versionName = "1.0.0"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    if (releaseKeystorePath != null) {
        val ksFile = file(releaseKeystorePath)
        require(ksFile.isFile) { "MACRODOC_ANDROID_KEYSTORE does not exist: $releaseKeystorePath" }
        require(!releaseKeystorePassword.isNullOrEmpty()) {
            "MACRODOC_ANDROID_KEYSTORE_PASSWORD must be set when MACRODOC_ANDROID_KEYSTORE is set"
        }
        require(!releaseKeyAlias.isNullOrBlank()) {
            "MACRODOC_ANDROID_KEY_ALIAS must be set when MACRODOC_ANDROID_KEYSTORE is set"
        }
        signingConfigs {
            create("release") {
                storeFile = ksFile
                storePassword = releaseKeystorePassword
                keyAlias = releaseKeyAlias
                keyPassword =
                    releaseKeyPassword?.takeIf { it.isNotEmpty() } ?: releaseKeystorePassword
                enableV1Signing = false
                enableV2Signing = true
                enableV3Signing = true
                enableV4Signing = false
            }
        }
        buildTypes {
            getByName("release") {
                signingConfig = signingConfigs.getByName("release")
            }
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    defaultConfig.buildConfigField("boolean", "MACRODOC_BUNDLE_CORE_CV", bundleCoreCv.toString())

    testOptions {
        unitTests.all {
            it.useJUnitPlatform()
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_21
        targetCompatibility = JavaVersion.VERSION_21
    }

    lint {
        abortOnError = true
        warningsAsErrors = true
        checkReleaseBuilds = true
        lintConfig = file("lint.xml")
    }

    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
        resources {
            excludes +=
                listOf(
                    "META-INF/INDEX.LIST",
                    "META-INF/*.kotlin_module",
                )
        }
    }

    sourceSets {
        getByName("main") {
            jniLibs.directories.add("../../../target/android-jni-libs")
        }
    }
}

tasks.withType<KotlinJvmCompile>().configureEach {
    compilerOptions {
        allWarningsAsErrors.set(true)
        extraWarnings.set(true)
    }
}

dependencies {
    constraints {
        // Lint resolves its own classpath, so it needs the constraints of the build script too.
        buildscript.configurations["classpath"].dependencyConstraints.forEach {
            add("androidLintTool", it)
        }
    }

    // Pure OSI Apache-2.0 JNA election for UniFFI control plane
    implementation("net.java.dev.jna:jna:5.17.0@aar")

    // Pinned AndroidX Compose Material 3 Expressive, WorkManager UIDT & Foldable Window
    implementation("androidx.activity:activity-compose:1.11.0")
    implementation("androidx.compose.material3:material3:1.5.0")
    implementation("androidx.work:work-runtime-ktx:2.11.0")
    implementation("androidx.window:window:1.5.0")

    testImplementation("org.junit.platform:junit-platform-engine:1.13.3") {
        exclude(group = "org.apiguardian", module = "apiguardian-api")
    }
    testRuntimeOnly("org.junit.platform:junit-platform-launcher:1.13.3") {
        exclude(group = "org.apiguardian", module = "apiguardian-api")
    }
}

abstract class StageCoreCvAssetsTask : DefaultTask() {
    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sourceDir: DirectoryProperty

    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    @TaskAction
    fun stage() {
        val outRoot = outputDir.get().asFile
        val coreCvOut = outRoot.resolve("core-cv")
        coreCvOut.deleteRecursively()
        coreCvOut.mkdirs()
        val src = sourceDir.get().asFile
        for (name in
            listOf(
                "mobilenetv4_docseg_320.onnx",
                "uvdoc_crease_65x45.onnx",
                "core-cv-models.sha256",
            )) {
            val file = src.resolve(name)
            if (file.isFile) {
                file.copyTo(coreCvOut.resolve(name), overwrite = true)
            }
        }
    }
}

abstract class StageUniFfiBindingsTask : DefaultTask() {
    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sourceDir: DirectoryProperty

    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    @TaskAction
    fun stage() {
        val outRoot = outputDir.get().asFile
        outRoot.deleteRecursively()
        outRoot.mkdirs()
        val srcRoot = sourceDir.get().asFile
        // UniFFI 0.33 emits `@file:Suppress("NAME_SHADOWING")` but does not suppress three
        // Kotlin 2.5 `extraWarnings` diagnostics on its generated boilerplate. Stage the
        // generated file with those three suppressions scoped exclusively to `uniffi/**` so
        // first-party `src/main/kotlin` and `src/test/kotlin` stay under full `extraWarnings`.
        val generatedSuppress =
            """@file:Suppress("NAME_SHADOWING", "REDUNDANT_RETURN_UNIT_TYPE", "REDUNDANT_VISIBILITY_MODIFIER", "CAN_BE_VAL")"""
        srcRoot
            .walkTopDown()
            .filter { it.isFile && it.extension == "kt" }
            .forEach { src ->
                val dst = outRoot.resolve(src.relativeTo(srcRoot).path)
                dst.parentFile.mkdirs()
                val text = src.readText(Charsets.UTF_8)
                val patched =
                    if (text.contains("""@file:Suppress("NAME_SHADOWING")""")) {
                        text.replaceFirst("""@file:Suppress("NAME_SHADOWING")""", generatedSuppress)
                    } else {
                        "$generatedSuppress\n$text"
                    }
                dst.writeText(patched, Charsets.UTF_8)
            }
    }
}

run {
    val uniffiBindingsDir = file("../../../target/bindings/kotlin")
    androidComponents {
        onVariants { variant ->
            val capName = variant.name.replaceFirstChar { it.uppercase() }
            val stageBindingsTask =
                tasks.register<StageUniFfiBindingsTask>("stage${capName}UniFfiBindings") {
                    sourceDir.set(uniffiBindingsDir)
                }
            variant.sources.kotlin?.addGeneratedSourceDirectory(
                stageBindingsTask,
                StageUniFfiBindingsTask::outputDir,
            )
            if (bundleCoreCv && !bundleCoreCvDir.isNullOrBlank()) {
                val srcDir = file(bundleCoreCvDir)
                val stageTask =
                    tasks.register<StageCoreCvAssetsTask>("stage${capName}CoreCvAssets") {
                        sourceDir.set(srcDir)
                    }
                variant.sources.assets?.addGeneratedSourceDirectory(
                    stageTask,
                    StageCoreCvAssetsTask::outputDir,
                )
            }
        }
    }
}
