import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.jetbrains.kotlin.gradle.tasks.KotlinCompile

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

// release 签名信息放在 gen/android/keystore.properties（已 gitignore）。
// 文件不存在时配置阶段直接失败：release 包必须签名才能安装，
// 静默回落到未签名产物等于把问题推迟到用户装不上 APK 的时候。
val keystorePropertiesFile = rootProject.file("keystore.properties")
if (!keystorePropertiesFile.exists()) {
    throw GradleException("缺少 keystore.properties，无法为 release 签名（参考 gen/android/keystore.properties）")
}
val keystoreProperties = Properties().apply {
    keystorePropertiesFile.inputStream().use { load(it) }
}

// 双包构建开关：正式版与测试版共用同一个 applicationId（覆盖安装、共用本地数据），
// 只靠两点区分——版本名加 `-data` 后缀、测试版打开 WebView 远程调试。
//
// 用 `providers.environmentVariable` 而不是 `System.getenv`：gradle 的配置缓存只跟踪
// provider 形式的环境变量读取。直接读环境变量时，开关改了配置缓存仍会命中旧值，
// 会打出一个「名字是正式版、实际却开着调试」的包，而且很难察觉。
val dataBuild = providers.environmentVariable("QINGQIAN_DATA_BUILD").getOrElse("0") == "1"

android {
    compileSdk = 37
    namespace = "com.qingqian.app"

    // Rust .so 保留解压打包（useLegacyPackaging）：从 APK 内直读的
    // 未压缩 so 加载路径更挑剔，解压装是最稳的口径
    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
    }
    androidResources {
        // AGP 默认的 ignoreAssetsPattern 带 `<dir>_*`，会把 assets 里所有
        // 下划线开头的目录整棵丢掉。Python 运行时里这种目录是常态
        // （stdlib 的 compression/_common、numpy 的 _core、_typing…），
        // 丢了不会报打包错，只会在手机上 import 时莫名找不到模块。
        // 这里只保留忽略 VCS 残留与点文件，其余一律打进包。
        ignoreAssetsPattern =
            "!.svn:!.git:!.ds_store:!*.scc:.*:!CVS:!thumbs.db:!picasa.ini:!*~"
    }
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        applicationId = "com.qingqian.app"
        // 31（Android 12）：定位注入必须能接管 `LocationManager.FUSED_PROVIDER`。
        // 低版本没有这个 provider，只能伪造 gps/network，OEM 的融合定位进程
        // 仍会给出真实坐标（微信这类走自家定位 SDK 的应用尤其明显）。
        // 按「不写兼容分支」的约定，直接抬到 31，而不是在运行时判断版本。
        minSdk = 31
        targetSdk = 37
        // 只发 64 位 ARM。ABI 由 RustPlugin 的 productFlavor 统一管理
        // （`-PabiList=arm64-v8a`），这里不重复声明，避免两处冲突。
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
        // 测试版标记：MainActivity 据此决定是否打开 WebView 远程调试。
        // release 下这是常量，R8 会把整段判断裁掉。
        buildConfigField("boolean", "WEBVIEW_DEBUG", dataBuild.toString())
    }
    signingConfigs {
        create("release") {
            storeFile = rootProject.file(keystoreProperties.getProperty("storeFile"))
            storePassword = keystoreProperties.getProperty("storePassword")
            keyAlias = keystoreProperties.getProperty("keyAlias")
            keyPassword = keystoreProperties.getProperty("keyPassword")
        }
    }
    buildTypes {
        getByName("debug") {
            // debug 也使用 release 签名：否则与手机上已装的正式包签名不一致，
            // adb install 会报 INSTALL_FAILED_UPDATE_INCOMPATIBLE，只能卸载重装，
            // 而卸载会连同本地账号凭证一起清掉。同签名可以覆盖安装、保留数据。
            signingConfig = signingConfigs.getByName("release")
            // dev_mobile.py 固定带 QINGQIAN_DATA_BUILD=1，debug 包同样标成 -data，
            // 这样「设置里看到的版本名」和「这个包是不是测试版」永远对得上
            versionNameSuffix = if (dataBuild) "-data" else ""
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
        }
        getByName("release") {
            signingConfig = signingConfigs.getByName("release")
            // 测试版在版本名上留痕：设置里能看到 `1.0-data`，
            // 避免把带调试开关的包当成正式版发出去
            versionNameSuffix = if (dataBuild) "-data" else ""
            optimization {
               enable = true
            }
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                *fileTree(".") {
                  include("**/*.pro")
                  exclude("build/**")
                }.files.toTypedArray()
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    buildFeatures {
        buildConfig = true
    }
}

// 安卓不提供代码执行：Chaquopy 运行时已退役（PyRuntime.kt 已删除），
// 需要跑代码的题在审题「能否手机完成」位被跳过，:agent 只留 docx/渲染。

// 保留校园撰写插件源码，所有构建变体均跳过它。
tasks.withType<KotlinCompile>().configureEach {
    exclude("**/XiaoyuanPlugin.kt")
}

/* 停用，保留原实现。
// 校园撰写（手写稿）运行期数据：只打 bin 字库。
// strokes/、skeleton/、ai-strokes.json 等明文数据库只用于生成 bin，
// 运行期不读，也绝不进入安装包。
val xiaoyuanAssets = layout.buildDirectory.dir("generated/xiaoyuan-assets")
val zipXiaoyuanData = tasks.register<Zip>("zipXiaoyuanData") {
    from(rootProject.projectDir.parentFile.parentFile.resolve("data/xiaoyuan")) {
        include("synth.bin", "synth2.bin", "dirt.bin")
    }
    archiveFileName.set("xiaoyuan-data.zip")
    destinationDirectory.set(xiaoyuanAssets)
    isPreserveFileTimestamps = false
    isReproducibleFileOrder = true
}
// AGP 9 起 SourceSet API 拒收 Provider（无法区分 generated/static），解包成静态目录；
// 任务依赖不能自动携带，靠下面对 *Assets 任务的显式 dependsOn 保证。
android.sourceSets.getByName("main").assets.srcDir(xiaoyuanAssets.get().asFile)
tasks.named("preBuild") { dependsOn(zipXiaoyuanData) }
// 与 xiaoyuan 同理：Gradle 会校验「消费了没有生产者的目录」，
// 资产合并任务必须显式依赖打包任务。
tasks.matching { it.name.endsWith("Assets") }.configureEach { dependsOn(zipXiaoyuanData) }

*/
kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = file("tauri.build.gradle.kts"))
