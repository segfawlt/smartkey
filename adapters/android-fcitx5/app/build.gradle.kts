import java.io.File

plugins {
    alias(libs.plugins.fcitx5.android.app.convention)
    alias(libs.plugins.fcitx5.android.plugin.app.convention)
    alias(libs.plugins.fcitx5.android.native.app.convention)
    alias(libs.plugins.fcitx5.android.build.metadata)
    alias(libs.plugins.fcitx5.android.data.descriptor)
}

android {
    namespace = "org.fcitx.fcitx5.android.plugin.smartkey"

    defaultConfig {
        applicationId = "org.fcitx.fcitx5.android.plugin.smartkey"

        @Suppress("UnstableApiUsage")
        externalNativeBuild {
            cmake {
                targets("smartkey")
            }
        }
    }

    buildFeatures {
        resValues = true
    }

    buildTypes {
        release {
            resValue("string", "app_name", "@string/app_name_release")
            proguardFile("proguard-rules.pro")
        }
        debug {
            resValue("string", "app_name", "@string/app_name_debug")
        }
    }

    packaging {
        jniLibs {
            excludes += setOf(
                "**/libc++_shared.so",
                "**/libFcitx5*"
            )
        }
    }
}

val syncSmartKeyAssets by tasks.registering {
    val repoRoot = rootProject.projectDir.resolve("../..")
    val addonConfSrc = file("src/main/fcitx5/addon/smartkey.conf")
    val enDictSrc = File(repoRoot, "crates/smartkey-core/assets/en_lexicon.skdict")
    val viDictSrc = File(repoRoot, "crates/smartkey-core/assets/vi_lexicon.skdict")
    val assetsRoot = file("src/main/assets")

    inputs.file(addonConfSrc)
    inputs.file(enDictSrc)
    inputs.file(viDictSrc)
    outputs.dir(assetsRoot.resolve("usr/share"))

    doLast {
        val addonDest = assetsRoot.resolve("usr/share/fcitx5/addon/smartkey.conf")
        addonDest.parentFile.mkdirs()
        addonConfSrc.copyTo(addonDest, overwrite = true)

        val dictsDest = assetsRoot.resolve("usr/share/smartkey/dicts")
        dictsDest.mkdirs()
        enDictSrc.copyTo(dictsDest.resolve("en.skdict"), overwrite = true)
        viDictSrc.copyTo(dictsDest.resolve("vi.skdict"), overwrite = true)
    }
}

afterEvaluate {
    tasks.named("generateDataDescriptor").configure {
        dependsOn(syncSmartKeyAssets)
    }
    tasks.matching {
        (it.name.startsWith("merge") && it.name.endsWith("Assets")) ||
            it.name.startsWith("lint")
    }.configureEach {
        dependsOn(syncSmartKeyAssets)
    }
}

dependencies {
    implementation(project(":lib:fcitx5"))
    implementation(libs.fcitx5.android.plugin.base)
}
