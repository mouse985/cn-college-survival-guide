package com.qingqian.app

import android.content.Context
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.webkit.WebView

/**
 * 不触发系统「安全键盘 / 加密键盘」的 WebView。
 *
 * 部分 ROM 的密码输入法只支持原生 EditText，接到 WebView 后会出现
 * 「键盘弹出来了但按键无效」。这里在 `onCreateInputConnection` 里把
 * 密码类 inputType 改写成普通文本，系统输入法就不会切到安全键盘；
 * 页面自己的密码框仍按原样显示圆点，输入内容与提交逻辑都不变。
 */
class NoSecureKeyboardWebView(context: Context) : WebView(context) {
    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        val connection = super.onCreateInputConnection(outAttrs)
        val variation = outAttrs.inputType and EditorInfo.TYPE_MASK_VARIATION
        if (variation == EditorInfo.TYPE_TEXT_VARIATION_PASSWORD ||
            variation == EditorInfo.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD ||
            variation == EditorInfo.TYPE_TEXT_VARIATION_WEB_PASSWORD
        ) {
            outAttrs.inputType =
                EditorInfo.TYPE_CLASS_TEXT or
                    EditorInfo.TYPE_TEXT_VARIATION_NORMAL or
                    // 不进入输入法的联想/词库，避免密码被键盘记住
                    EditorInfo.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        }
        return connection
    }
}
