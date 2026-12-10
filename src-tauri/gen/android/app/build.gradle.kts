import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("com.chaquo.python")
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

    // 端内 Python 解释器放在 lib/ 下执行：必须解压到 nativeLibraryDir，
    // 否则 targetSdk >= 29 的 SELinux 策略会拒绝 exec 应用目录里的二进制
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

// 端内 Python 运行时。业务代码不放在 src/main/python：
// 智能体生成的脚本在题目目录里，运行时用 exec 执行，不经过 Chaquopy 的编译期。
// 这里只负责把 CPython 3.13 与预置 C 扩展打进 jniLibs。
chaquopy {
    defaultConfig {
        version = "3.13"
        // 构建机上的 Python：Chaquopy 用它建 venv、跑 pip。
        // 不写死的话插件会去 PATH 里找 `py`/`python`，本机 PATH 上第一个 `py`
        // 是一个带非法字符的第三方插件目录，配置阶段就直接失败。
        buildPython("D:/miniconda3/python.exe")
        // 智能体的安卓能力边界就由这里决定：只有这四类库可用，
        // 题面点名其它库（scipy/sklearn/…）时审题会判 needs_native 并跳过。
        // 少了它们，作图/数据分析题会跑到一半反复探测 sys.path 最后失败。
        pip {
            install("numpy")
            install("pandas")
            install("matplotlib")
            install("pillow")
        }
    }
}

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
// 任务依赖不能自动携带，靠下面第 ~162 行对 *Assets 任务的显式 dependsOn 保证。
// 与 harness 目录（.get().asFile）同一写法。
android.sourceSets.getByName("main").assets.srcDir(xiaoyuanAssets.get().asFile)
tasks.named("preBuild") { dependsOn(zipXiaoyuanData) }
// 与 harness 同理：Gradle 会校验「消费了没有生产者的目录」，
// 资产合并任务必须显式依赖打包任务。
tasks.matching { it.name.endsWith("Assets") }.configureEach { dependsOn(zipXiaoyuanData) }

// 安卓与桌面共用同一份 Python 执行外壳 harness.py：
// 「执行 + 自动存图 + 收集 figures」只在那一份里实现。
// 早先 PyRuntime.kt 自己重写了一遍执行逻辑，安卓就永远拿不到 figures[]，
// 模型没有图片绝对路径可插，Word 里的图表只能留空。
// 这里把它在构建期拷进 Chaquopy 的 python 源目录，不在仓库里再存一份副本。
// 注意 python 源目录挂在 chaquopy.sourceSets 下，不是 android.sourceSets。
val harnessDir = layout.buildDirectory.dir("generated/harness").get().asFile
val syncHarness = tasks.register<Copy>("syncHarness") {
    from(rootProject.file("../../resources/python/harness.py"))
    into(harnessDir)
}
tasks.named("preBuild") { dependsOn(syncHarness) }

chaquopy {
    sourceSets {
        getByName("main") {
            srcDir(harnessDir)
        }
    }
}

// Chaquopy 把上面的目录当输入，必须显式声明「谁先跑」：
// Gradle 9 会校验「用了没有生产者的目录」，缺这行配置阶段就直接失败。
// SourceDirectorySet 在这版 Gradle 的 Kotlin DSL 里没有 builtBy，
// 只能挂在消费方任务上。
tasks.matching { it.name.endsWith("PythonSources") || it.name.endsWith("PythonAssets") }
    .configureEach { dependsOn(syncHarness) }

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
