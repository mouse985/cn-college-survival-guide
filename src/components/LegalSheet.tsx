import { Suspense, lazy, useEffect } from "react";
import type { LegalDoc } from "../legal";
import { pushBackHandler } from "../backNav";

// 与更新日志同一策略：Markdown + KaTeX 体积不小，改成动态导入后
// 只有真正打开文档/日志时才加载，不拖慢启动。
const MarkdownBody = lazy(() => import("./MarkdownBody"));

interface Props {
  doc: LegalDoc;
  onClose: () => void;
}

/**
 * 法律文档弹窗。
 *
 * 覆盖层 + 返回键关闭，与地图选点、签到码弹窗同一套交互；
 * 正文用 MarkdownBody 渲染，表格与加粗都能正常显示。
 * 这里刻意不新开浏览器窗口：桌面端 Tauri 里开新窗口会脱离应用外观，
 * 移动端更不现实。
 */
export default function LegalSheet({ doc, onClose }: Props) {
  // 返回键先关弹窗，而不是直接退出登录页
  useEffect(() => pushBackHandler(onClose), [onClose]);

  return (
    <div className="modal-mask" onClick={onClose}>
      <div className="modal legal-sheet" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <span className="modal-title">{doc.title}</span>
          <button
            className="modal-close"
            type="button"
            onClick={onClose}
            aria-label="关闭"
          >
            ×
          </button>
        </div>
        <div className="legal-body">
          <Suspense fallback={<div className="spinner spinner-sm" />}>
            <MarkdownBody text={doc.body} />
          </Suspense>
        </div>
      </div>
    </div>
  );
}
