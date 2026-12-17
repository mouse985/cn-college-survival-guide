import type { ComponentProps } from "react";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import rehypeKatex from "rehype-katex";
import "katex/dist/katex.min.css";
import { openWebPage } from "../api";
import { alertDialog } from "../dialog";

interface Props {
  /** 服务端下发的 Markdown 原文 */
  text: string;
}

/**
 * Markdown 链接统一交给原生内置浏览器。
 *
 * 安卓端只有一个主 WebView：直接让 <a href> 导航会把青签页面整页替换，
 * 返回键监听随页面一起销毁，用户再也回不来。openWebPage 由独立的
 * PlatformWebActivity 承载（桌面端是独立窗口），自带返回/刷新/关闭。
 *
 * 保留 href 是为了长按复制与读屏识别链接；点击事件不再交给 WebView 导航。
 */
function MarkdownLink({ href, title, children }: ComponentProps<"a">) {
  return (
    <a
      href={href}
      title={title}
      onClick={(event) => {
        event.preventDefault();
        if (href === undefined) return;
        void openWebPage(href).catch((e) => {
          console.error("打开内置浏览器失败", e);
          void alertDialog({ message: String(e) });
        });
      }}
    >
      {children}
    </a>
  );
}

/**
 * 更新日志正文渲染：Markdown 排版 + KaTeX 公式。
 *
 * 支持 GFM（表格、任务列表、删除线）与 `$行内公式$` / `$$块级公式$$`。
 * 刻意不启用 rehype-raw：这段文本来自服务端，原始 HTML 必须被转义，
 * 否则库里一条带 <script> 的记录就能在客户端执行。
 */
export default function MarkdownBody({ text }: Props) {
  return (
    <div className="md-body">
      <Markdown
        remarkPlugins={[remarkGfm, remarkMath]}
        rehypePlugins={[rehypeKatex]}
        components={{ a: MarkdownLink }}
      >
        {text}
      </Markdown>
    </div>
  );
}
