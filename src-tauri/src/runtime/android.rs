//! 安卓端：Chaquopy 的 CPython 3.13 在 `:agent` 进程内执行
//!
//! 不落解释器文件、不 exec、不 dlopen 私有目录：
//! 解释器随 APK 装在 nativeLibraryDir，由 Chaquopy 初始化；
//! 这里只把 code 与 cwd 交给 Kotlin 的 `PyRuntime.run`。

use crate::error::{AppError, Result};
use jni::objects::{JString, JValue};
use jni::{JNIEnv, JavaVM};
use serde_json::Value;
use std::path::Path;
use std::sync::OnceLock;

static VM: OnceLock<JavaVM> = OnceLock::new();

/// `:agent` 进程首次进入 JNI 时调用；重复调用无副作用
pub fn init(env: &mut JNIEnv) {
    if VM.get().is_some() {
        return;
    }
    if let Ok(vm) = env.get_java_vm() {
        let _ = VM.set(vm);
    }
}

/// 取走未决 Java 异常并清空，返回 `toString` 文本
///
/// 带未决异常的 JNI 调用会直接 abort 整个进程
/// （`JNI NewStringUTF called with pending exception`），
/// 所以任何可能抛异常的调用失败后，都必须先清掉异常再构造错误文本。
fn take_exception(env: &mut JNIEnv) -> Option<String> {
    // jni 0.21 的 `exception_occurred` 返回 `Result<JThrowable>`（无异常时是 null），
    // 不能直接当 Option 用；先用 `exception_check` 判断有没有。
    if !matches!(env.exception_check(), Ok(true)) {
        return None;
    }
    let throwable = env.exception_occurred().ok();
    let _ = env.exception_clear();
    let throwable = throwable?;
    let text = env
        .call_method(&throwable, "toString", "()Ljava/lang/String;", &[])
        .ok()
        .and_then(|value| value.l().ok())
        .filter(|obj| !obj.is_null())
        // `get_string` 借的是临时 `JString`，必须在闭包里立刻转成 String，
        // 否则返回的可变引用会指向已释放的临时值。
        .and_then(|obj| {
            env.get_string(&JString::from(obj))
                .ok()
                .map(|s| s.to_string_lossy().into_owned())
        });
    Some(text.unwrap_or_else(|| "Java 异常（无描述）".to_string()))
}

/// JNI 调用失败 → 可读错误（顺带清掉未决异常）
fn api_error(env: &mut JNIEnv, message: String) -> AppError {
    match take_exception(env) {
        Some(detail) => AppError::Api(format!("{message}: {detail}")),
        None => AppError::Api(message),
    }
}

pub fn run(args: &Value, task_dir: &Path) -> Result<String> {
    let vm = VM.get().ok_or_else(|| {
        AppError::Api("Python 运行时未初始化：:agent 进程没有调用 runtime::android::init".into())
    })?;

    let code = args.get("code").and_then(Value::as_str).unwrap_or("");
    if code.trim().is_empty() {
        return Err(AppError::Api("run_python 缺少 code 参数".into()));
    }
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        // 90 秒：数据分析脚本在模拟器（ARM 转译）上本来就慢，
        // 60 秒会把「bootstrap + 出图」这种正常脚本砍在半路，
        // 图和 stdout 一起丢，模型只能退化成不画图。
        .unwrap_or(90_000)
        .clamp(1_000, 120_000);

    let cwd = task_dir.to_string_lossy().to_string();
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| AppError::Api(format!("附加 JNI 线程失败: {e}")))?;

    let code_j = match env.new_string(code) {
        Ok(value) => value,
        Err(e) => return Err(api_error(&mut env, format!("构造 code 字符串失败: {e}"))),
    };
    let cwd_j = match env.new_string(&cwd) {
        Ok(value) => value,
        Err(e) => return Err(api_error(&mut env, format!("构造 cwd 字符串失败: {e}"))),
    };
    let code_obj: jni::objects::JObject = code_j.into();
    let cwd_obj: jni::objects::JObject = cwd_j.into();
    let class = match env.find_class("com/qingqian/app/PyRuntime") {
        Ok(value) => value,
        Err(e) => return Err(api_error(&mut env, format!("找不到 PyRuntime: {e}"))),
    };

    // 签名必须与 `PyRuntime.run` 的 `@JvmStatic` 声明一致；
    // 不一致时这里的报错会带出 NoSuchMethodError 的原文，而不是让进程 abort。
    let result = match env.call_static_method(
        class,
        "run",
        "(Ljava/lang/String;Ljava/lang/String;J)Ljava/lang/String;",
        &[
            JValue::Object(&code_obj),
            JValue::Object(&cwd_obj),
            JValue::Long(timeout_ms as i64),
        ],
    ) {
        Ok(value) => value,
        Err(e) => return Err(api_error(&mut env, format!("调用 PyRuntime.run 失败: {e}"))),
    };

    let obj = result
        .l()
        .map_err(|e| AppError::Api(format!("PyRuntime.run 返回类型错误: {e}")))?;
    if obj.is_null() {
        return Err(AppError::Api("PyRuntime.run 返回 null".into()));
    }
    let text: String = env
        .get_string(&JString::from(obj))
        .map_err(|e| AppError::Api(format!("读取 PyRuntime.run 返回值失败: {e}")))?
        .into();
    Ok(text)
}
