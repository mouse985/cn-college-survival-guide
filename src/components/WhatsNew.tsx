import { lazy, Suspense, useEffect, useState } from "react";
import { checkUpdateShared, type UpdateInfo } from "../api";
import { pushBackHandler } from "../backNav";

// Markdown + KaTeX 体积不小，按需加载：只有真的要弹日志时才拉这个 chunk，
// 不拖慢应用冷启动（资源都在本地包里，加载耗时只在毫秒级）。
const MarkdownBody = lazy(() => import("./MarkdownBody"));

/**
 * 本次进程内是否已经弹过。
 *
 * 「每次启动触发」的粒度是进程，不是页面：用户从平台页进账号页再返回，
 * 不能又弹一次。模块级变量随应用启动重置，正好对应这个语义。
 */
let shownThisLaunch = false;

/**
 * 平台页的更新日志弹窗。
 *
 * 数据直接复用版本接口返回的 changelog（服务端 `moon_client_version.changelog`），
 * 不额外维护一份公告表：发版时写进库里的更新说明，就是用户启动时看到的内容。
 *
 * 两种情况不弹：
 * 1. 有新版本 —— UpdateGate 的更新弹窗已经展示了同一份 changelog，再弹一次是重复打扰；
 * 2. 版本查询失败或 changelog 为空 —— 离线启动不该被一个空弹窗拦住。
 */
export default function WhatsNew() {
  const [info, setInfo] = useState<UpdateInfo | null>(null);

  useEffect(() => {
    if (shownThisLaunch) return;
    let alive = true;
    checkUpdateShared()
      .then((result) => {
        if (!alive || shownThisLaunch) return;
        shownThisLaunch = true;
        if (result.hasUpdate) return;
        if (result.changelog.trim() === "") return;
        setInfo(result);
      })
      .catch((e) => console.error("更新日志加载失败", e));
    return () => {
      alive = false;
    };
  }, []);

  // Android 返回键先关弹窗，而不是直接退出平台页
  useEffect(() => {
    if (info === null) return;
    return pushBackHandler(() => setInfo(null));
  }, [info]);

  if (info === null) return null;

  return (
    <div className="modal-mask">
      <div className="modal">
        <div className="modal-head">
          <span className="modal-title">更新日志</span>
          <button
            className="modal-close"
            onClick={() => setInfo(null)}
            aria-label="关闭"
          >
            ×
          </button>
        </div>

        <p className="perm-body">
          版本 v{info.latestVersion}
          {info.publishTime !== "" && ` · ${info.publishTime}`}
        </p>

        <Suspense fallback={<p className="perm-body">{info.changelog}</p>}>
          <MarkdownBody text={info.changelog} />
        </Suspense>

        <div className="perm-actions">
          <button className="btn-primary" onClick={() => setInfo(null)}>
            知道了
          </button>
        </div>
      </div>
    </div>
  );
}
