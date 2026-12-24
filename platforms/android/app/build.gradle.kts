plugins {
    id("com.android.application")
}

android {
    namespace = "org.fragd.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "org.fragd.app"
        minSdk = 24
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // Open-source CI build: signed with the standard debug keystore so
            // the APK is directly installable. Replace with your own keystore
            // for store distribution.
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    sourceSets["main"].assets.srcDirs("src/main/assets")
}

// Keep the shared web UI in sync with the repository root before every build.
val syncWebAssets by tasks.registering(Copy::class) {
    from(rootProject.file("../../web"))
    into(layout.projectDirectory.dir("src/main/assets/web"))
}

tasks.named("preBuild") {
    dependsOn(syncWebAssets)
}
