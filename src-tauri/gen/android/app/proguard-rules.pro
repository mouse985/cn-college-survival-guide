# Add project specific ProGuard rules here.
# You can control the set of applied configuration files using the
# proguardFiles setting in build.gradle.
#
# For more details, see
#   http://developer.android.com/guide/developing/tools/proguard.html

# If your project uses WebView with JS, uncomment the following
# and specify the fully qualified class name to the JavaScript interface
# class:
#-keepclassmembers class fqcn.of.javascript.interface.for.webview {
#   public *;
#}

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile

# ---------- Tauri / 反射 / JNI 必需 ----------

# @TauriPlugin / @Command 通过注解反射调用，注解本身与运行时都要保留
-keepattributes *Annotation*
-keep class app.tauri.** { *; }

# Tauri 通过字符串类名加载插件，类名不能被混淆
-keep class com.qingqian.app.*Plugin { *; }

# Manifest 里声明的组件
-keep class com.qingqian.app.MainActivity { *; }
-keep class com.qingqian.app.PlatformWebActivity { *; }
-keep class com.qingqian.app.SignMonitorService { *; }
-keep class com.qingqian.app.StudyOverlayService { *; }
-keep class com.qingqian.app.StudyAlarmReceiver { *; }

# JNI 方法名与类名是 .so 里写死的，混淆会导致 UnsatisfiedLinkError
-keepclasseswithmembernames class com.qingqian.app.CoreBridge {
    native <methods>;
}

# 这两个类是 Rust 用 find_class("com/qingqian/app/...") 按「类名 + 方法名」直接调的，
# 不走 Tauri 插件、不受 *Plugin 规则保护。被 R8 改名后的后果是运行时
# NoSuchMethodError：AgentLauncher.launch 缺失会让 :core 每 20~40 秒崩一次，
# 作业队列跟着反复续跑、重复覆盖作答；StopController 失效则「停止」按钮只停一半。
-keep class com.qingqian.app.AgentLauncher { *; }
-keep class com.qingqian.app.StopController { *; }

# 定位插件由 Tauri 反射加载
-keep class com.qingqian.mocklocation.** { *; }

# 安卓原生画面层（远控）。Rust 通过 find_class("com/qingqian/app/RcVideo") +
# 静态方法名直调 feed / uptimeMs / surfaceEpoch，Kotlin 内部对这些方法**没有任何
# 引用**，R8 会把它们当死代码删掉。后果不是黑屏而是直接崩：
#   FATAL EXCEPTION: Thread-12
#   java.lang.NoSuchMethodError: no static method "Lcom/qingqian/app/RcVideo;.surfaceEpoch()I"
# （2026-11-30 07:58 现场，画面即将出现的一瞬间）
# nativeBind 声明本身有 Kotlin 调用方，但跨语言契约一起保住更省心。
-keep class com.qingqian.app.RcVideo { *; }
