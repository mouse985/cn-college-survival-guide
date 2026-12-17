import { useCallback, useEffect, useState, type FormEvent } from "react";
import type { AccountInfo, Platform } from "../types";
import {
  addRenCaiYaAccount,
  listAccountIssues,
  listAccounts,
  listRenCaiYaAccounts,
  logoutAccount,
  logoutRenCaiYaAccount,
  webLogin,
} from "../api";
import { confirmDialog } from "../dialog";
import AccountTile from "../components/AccountTile";

interface Props {
  platform: Platform;
  onBack: () => void;
  onOpen: (account: AccountInfo) => void;
  /** 学习通账号上抛给 App，功能页（代签）要用 */
  onAccounts: (accounts: AccountInfo[]) => void;
}

const TITLE: Record<Platform, string> = {
  chaoxing: "学习通",
  rencaiya: "人才呀博思 2.0",
};

const NOTE: Record<Platform, string> = {
  chaoxing: "手机号 + 密码网页登录",
  rencaiya: "原始网页登录 · 登录后自动返回",
};

/** 平台账号页：正方形账号标签 + 加号添加 + 点标签进账号信息 */
export default function AccountsPage({ platform, onBack, onOpen, onAccounts }: Props) {
  const [accounts, setAccounts] = useState<AccountInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  // 监控发现的凭证过期：uid → 原因，直接盖在账号标签上提示重登
  const [issues, setIssues] = useState<Record<string, string>>({});

  // 学习通的添加方式：弹窗里输入手机号 + 密码
  const [adding, setAdding] = useState(false);
  const [loggingIn, setLoggingIn] = useState(false);
  const [phone, setPhone] = useState("");
  const [password, setPassword] = useState("");
  const [loginError, setLoginError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    setRefreshing(true);
    setError(null);
    try {
      // 账号列表与凭证告警并行拉，避免先渲染一版「正常」再变红
      const [list, allIssues] = await Promise.all([
        platform === "chaoxing" ? listAccounts() : listRenCaiYaAccounts(),
        listAccountIssues(),
      ]);
      setAccounts(list);
      setIssues(
        Object.fromEntries(
          allIssues
            .filter((i) => i.platform === platform)
            .map((i) => [i.uid, i.reason] as const),
        ),
      );
      if (platform === "chaoxing") onAccounts(list);
    } catch (e) {
      setError(String(e));
    } finally {
      setRefreshing(false);
    }
  }, [platform, onAccounts]);

  useEffect(() => {
    setAccounts(null);
    refresh();
  }, [refresh]);

  const submitLogin = async (e: FormEvent) => {
    e.preventDefault();
    if (phone.trim() === "" || password === "") {
      setLoginError("请输入手机号和密码");
      return;
    }
    setLoginError(null);
    setLoggingIn(true);
    try {
      await webLogin(phone.trim(), password);
      // 密码只在这一次请求里用，成功后立刻清掉
      setPassword("");
      setAdding(false);
      await refresh();
    } catch (err) {
      setLoginError(String(err));
    } finally {
      setLoggingIn(false);
    }
  };

  const startAdd = async () => {
    setError(null);
    if (platform === "chaoxing") {
      setAdding(true);
      return;
    }
    // 博思：拉起原始网页，登录成功后 Activity 自动抓 Cookie 并关闭
    setAdding(true);
    try {
      await addRenCaiYaAccount();
      await refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setAdding(false);
    }
  };

  const remove = async (uid: string) => {
    const ok = await confirmDialog({
      title: "删除账号",
      message: "删除这个账号及其在本机保存的登录信息？",
      confirmText: "删除",
      danger: true,
    });
    if (!ok) return;
    try {
      if (platform === "chaoxing") {
        await logoutAccount(uid);
      } else {
        await logoutRenCaiYaAccount(uid);
      }
      await refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <div className="page">
      <header className="page-head">
        <button className="icon-btn" onClick={onBack} aria-label="返回平台列表">
          ‹
        </button>
        <div className="detail-title">
          <h1 className="logo logo-sm">{TITLE[platform]}</h1>
          <p className="tagline">{NOTE[platform]}</p>
        </div>
        <button
          className={`icon-btn ${refreshing ? "spinning" : ""}`}
          onClick={refresh}
          disabled={refreshing}
          aria-label="刷新账号"
        >
          ⟳
        </button>
      </header>

      {error !== null && <div className="banner banner-error">{error}</div>}

      {platform === "rencaiya" && adding && (
        <div className="banner banner-warn">正在等待网页登录完成…</div>
      )}

      {platform === "chaoxing" && adding && (
        <div
          className="modal-mask"
          onClick={() => {
            if (!loggingIn) setAdding(false);
          }}
        >
          <form
            className="modal"
            onSubmit={submitLogin}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-head">
              <span className="modal-title">添加学习通账号</span>
              <button
                className="modal-close"
                type="button"
                onClick={() => setAdding(false)}
                disabled={loggingIn}
                aria-label="关闭"
              >
                ×
              </button>
            </div>
            <input
              className="input"
              value={phone}
              onChange={(e) => setPhone(e.target.value)}
              placeholder="手机号"
              inputMode="numeric"
              autoComplete="username"
            />
            <input
              className="input pw-mask"
              type="text"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder="密码"
              autoComplete="current-password"
              spellCheck={false}
            />
            {loginError !== null && <div className="banner banner-error">{loginError}</div>}
            <button className="btn-primary" type="submit" disabled={loggingIn}>
              {loggingIn ? "登录中…" : "登录"}
            </button>
          </form>
        </div>
      )}

      {accounts === null && error === null && (
        <div className="empty">
          <div className="spinner" />
          <p>正在加载账号…</p>
        </div>
      )}

      {accounts !== null && (
        <div className="tile-grid">
          {accounts.map((a, i) => {
            // 本地凭证异常优先，其次是监控发现的过期告警
            const issue = a.error ?? issues[a.uid] ?? null;
            return (
              <AccountTile
                key={`${a.uid}-${i}`}
                index={i}
                name={a.name ?? a.uid}
                sub={
                  issue ??
                  ([a.school ?? "", a.stu_no !== null ? `学号 ${a.stu_no}` : ""]
                    .filter((s) => s !== "")
                    .join(" · ") || `UID ${a.uid}`)
                }
                broken={issue !== null}
                onOpen={issue === null ? () => onOpen(a) : undefined}
                onDelete={() => remove(a.uid)}
              />
            );
          })}
          <button className="tile tile-add" onClick={startAdd} disabled={adding}>
            <span className="tile-plus">+</span>
            <span className="tile-sub">添加账号</span>
          </button>
        </div>
      )}
    </div>
  );
}
