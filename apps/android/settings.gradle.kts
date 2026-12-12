pluginManagement {
    repositories { google(); mavenCentral(); gradlePluginPortal() }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
        // Pinned upstream Maven archive. Only the Android TLS bridge comes from here.
        maven {
            url = uri("https://raw.githubusercontent.com/rustls/rustls-platform-verifier/1aa691352a5e0c215210dfc9a3c2f2078639dc91/android-release-support/maven/")
            content { includeModule("org.rustls", "rustls-platform-verifier") }
        }
    }
}
rootProject.name = "thematrix-app"
include(":engine")
project(":engine").projectDir = file("../../sdk/android")
