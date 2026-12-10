buildscript {
    repositories {
        maven("https://maven.aliyun.com/repository/google")
        maven("https://maven.aliyun.com/repository/central")
        maven("https://maven.aliyun.com/repository/gradle-plugin")
        google()
        mavenCentral()
    }
    dependencies {
        classpath("com.android.tools.build:gradle:9.3.1")
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.2.10")
        // 端内 Python 运行时：Chaquopy 负责把 CPython 3.13 与预置 C 扩展
        // 打成 jniLibs。它只是打包器，运行时由我们自己的 JNI 桥调用。
        classpath("com.chaquo.python:gradle:17.2.0")
    }
}

allprojects {
    repositories {
        maven("https://maven.aliyun.com/repository/google")
        maven("https://maven.aliyun.com/repository/central")
        maven("https://maven.aliyun.com/repository/gradle-plugin")
        // LSPosed 模块编译期依赖的 Xposed API
        maven("https://api.xposed.info/")
        google()
        mavenCentral()
    }
}

tasks.register("clean").configure {
    delete("build")
}

