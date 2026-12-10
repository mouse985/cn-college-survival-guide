import terms from "./terms.md?raw";
import privacy from "./privacy.md?raw";
import eula from "./eula.md?raw";
import disclaimer from "./disclaimer.md?raw";

/** 一份法律文档：标题 + Markdown 原文（构建时以字符串打进包里，离线可读） */
export interface LegalDoc {
  key: string;
  title: string;
  body: string;
}

/**
 * 四份互相独立的文档。
 *
 * 《隐私保护指引》被强制拆成独立文件，不折叠进用户协议：
 * 收集了什么、发给谁、存多久这些内容必须能被单独定位与引用。
 */
export const LEGAL_DOCS: LegalDoc[] = [
  { key: "terms", title: "用户使用协议", body: terms },
  { key: "privacy", title: "隐私保护指引", body: privacy },
  { key: "eula", title: "最终用户许可协议", body: eula },
  { key: "disclaimer", title: "免责声明", body: disclaimer },
];
