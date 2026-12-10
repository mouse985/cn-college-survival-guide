package com.qingqian.app

/**
 * `:core` 进程内 Rust runtime 的就绪标记。
 *
 * 以前它是「主进程里 Tauri runtime 起来了」的意思，挂在 Activity 的启动链上；
 * 路线 B 之后刷课逻辑整体搬到了 `android:process=":core"`，判定对象也跟着变成一个
 * 问题：**这个进程实例里有没有 Rust 在跑**。
 *
 * 唯一写入点是 [CoreBridge.start]（`nativeStartCore` 的返回值），因此它与
 * `:core` 进程的生死严格一致：
 *
 * - 进程活着、runtime 起好了 → true，闹钟回调只负责持锁催活；
 * - 进程被系统回收后又被闹钟拉起来 → 静态量回到 false，闹钟回调重新拉起
 *   [StudyOverlayService]，由 Service 的 `onCreate` 再走一遍 [CoreBridge.start]。
 *
 * 进程死亡时静态量自然重置，不需要手动清。
 */
object RuntimeState {
    @Volatile
    var ready = false
}
