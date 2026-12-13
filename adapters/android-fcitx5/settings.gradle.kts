pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
        maven("https://maven.fcitx.workers.dev")
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
        maven("https://maven.fcitx.workers.dev")
    }
    versionCatalogs {
        create("libs") {
            plugin("kotlin.android", "org.jetbrains.kotlin.android").version("2.4.10")

            version("android", "9.3.1")
            plugin("android.application", "com.android.application").versionRef("android")
            plugin("android.library", "com.android.library").versionRef("android")

            plugin("aboutlibraries", "com.mikepenz.aboutlibraries.plugin").version("14.2.1")
            library("android.desugarJDKLibs", "com.android.tools", "desugar_jdk_libs").version("2.1.5")

            version("main", "0.1.3")

            fun pluginA(id: String) = plugin("fcitx5-android.$id", "org.fcitx.fcitx5.android.$id").versionRef("main")
            pluginA("app-convention")
            pluginA("lib-convention")
            pluginA("plugin-app-convention")
            pluginA("build-metadata")
            pluginA("data-descriptor")
            pluginA("fcitx-component")
            pluginA("fcitx-headers")
            pluginA("native-app-convention")
            pluginA("native-lib-convention")

            fun libraryA(id: String) = library("fcitx5-android.$id", "org.fcitx.fcitx5.android.lib", id).versionRef("main")
            libraryA("plugin_base")
            libraryA("common")
        }
    }
}
rootProject.name = "fcitx5-android-plugin-smartkey"
include(":app")
include(":lib:fcitx5")
