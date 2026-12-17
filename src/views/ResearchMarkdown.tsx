import type { ComponentProps } from "react";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import rehypeKatex from "rehype-katex";
import "katex/dist/katex.min.css";

interface Props {
  /** Markdown 原文（科研笔记 / 工程文件夹文档） */
  text: string;
  /** 链接点击回调：工作台内嵌浏览器导航（不弹新窗口）；不传则点击不跳转 */
  onOpenLink?: (url: string) => void;
}

/**
 * 科研助手统一的 Markdown 渲染：GFM（表格/任务列表）+ KaTeX 公式。
 * 链接一律 preventDefault：Tauri 主窗口 webview 里放行 <a href> 会把整个
 * 页面导航走，科研会话直接丢失；点击交给宿主（切到工作台浏览器页签导航）。
 */
export default function ResearchMarkdown({ text, onOpenLink }: Props) {
  const Link = ({ href, children }: ComponentProps<"a">) => (
    <a
      href={href}
      title={href}
      onClick={(e) => {
        e.preventDefault();
        if (href && onOpenLink) onOpenLink(href);
      }}
    >
      {children}
    </a>
  );
  return (
    <div className="ra-md">
      <Markdown remarkPlugins={[remarkGfm, remarkMath]} rehypePlugins={[rehypeKatex]} components={{ a: Link }}>
        {text}
      </Markdown>
    </div>
  );
}
