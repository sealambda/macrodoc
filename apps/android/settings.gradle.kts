// SPDX-License-Identifier: MPL-2.0
pluginManagement {
    repositories {
        google {
            content {
                includeGroupByRegex("com\\.android.*")
                includeGroupByRegex("androidx.*")
                includeGroupByRegex("com\\.google\\.devtools.*")
                includeGroupByRegex("com\\.google\\.testing.*")
            }
        }
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google {
            content {
                excludeGroupByRegex("com\\.google\\.android\\.gms.*")
                excludeGroupByRegex("com\\.google\\.mlkit.*")
                excludeGroupByRegex("com\\.google\\.firebase.*")
                excludeGroup("com.google.android.aicore")
                excludeGroup("com.google.android.play")
            }
        }
        mavenCentral()
    }
}

rootProject.name = "macrodoc-android"

include(":app")
