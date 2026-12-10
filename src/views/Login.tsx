import { useEffect, useState, type FormEvent } from "react";
import {
  userLogin,
  userRegister,
  userResetPassword,
  userSendCode,
  userSendResetCode,
} from "../api";
import type { AuthStatus } from "../types";
import LegalSheet from "../components/LegalSheet";
import { LEGAL_DOCS, type LegalDoc } from "../legal";

interface Props {
  /** 启动时自检登录态失败的原因（读盘异常等），直接展示在表单上方 */
  initialError?: string | null;
  onLoggedIn: (status: AuthStatus) => void;
}

type Mode = "login" | "register" | "reset";

/**
 * 常见海外邮箱域名。
 *
 * 注册验证码由青签服务端通过邮件发出，海外邮箱（尤其 Gmail）在国内投递
 * 经常被延迟或直接拦掉，用户会卡在"点了获取验证码但没收到"这一步。
 * 这里只做提示，不拦截——万一确实只有海外邮箱，也应允许继续。
 */
const OVERSEAS_MAIL_DOMAINS = [
  "gmail.com",
  "googlemail.com",
  "outlook.com",
  "hotmail.com",
  "live.com",
  "yahoo.com",
  "icloud.com",
  "me.com",
  "proton.me",
  "protonmail.com",
  "aol.com",
];

/** 取邮箱域名（小写）；还不像邮箱时返回空串 */
function mailDomain(value: string): string {
  const at = value.lastIndexOf("@");
  return at < 0 ? "" : value.slice(at + 1).trim().toLowerCase();
}

/**
 * 登录 / 注册 / 重置密码页：强制门禁，未登录进不了主界面。
 *
 * 只做「邮箱 + 密码」「邮箱验证码注册」和「邮箱验证码重置密码」，不做第三方登录。
 * 重置密码走服务端的 reset_password 验证码，与注册验证码在服务端按用途隔离。
 */
export default function Login({ initialError = null, onLoggedIn }: Props) {
  const [mode, setMode] = useState<Mode>("login");
  const [error, setError] = useState<string | null>(initialError);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // 协议同意：本次会话内有效。未勾选时不允许登录/注册，但不静默拦截——
  // 点按钮会在表单上方给出提示，并把圆点标红。
  const [agreed, setAgreed] = useState(false);
  const [agreeNudge, setAgreeNudge] = useState(false);
  const [legal, setLegal] = useState<LegalDoc | null>(null);

  const toggleAgree = () => {
    setAgreed((prev) => !prev);
    setAgreeNudge(false);
  };

  // 登录表单
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");

  // 注册表单
  const [username, setUsername] = useState("");
  const [regEmail, setRegEmail] = useState("");
  const [code, setCode] = useState("");
  const [regPassword, setRegPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [sending, setSending] = useState(false);
  const [countdown, setCountdown] = useState(0);

  // 重置密码表单
  const [resetEmail, setResetEmail] = useState("");
  const [resetCode, setResetCode] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [confirmNewPassword, setConfirmNewPassword] = useState("");

  // 验证码倒计时：用一条 setTimeout 链，卸载时自动清掉，不会遗留定时器
  useEffect(() => {
    if (countdown <= 0) return;
    const timer = setTimeout(() => setCountdown((n) => n - 1), 1000);
    return () => clearTimeout(timer);
  }, [countdown]);

  const switchMode = (next: Mode) => {
    setMode(next);
    setError(null);
    setNotice(null);
  };

  /** 未勾选协议时的统一拦截：给出可操作的提示，而不是让按钮"点了没反应" */
  const requireAgree = (): boolean => {
    if (agreed) return true;
    setError("请先阅读并勾选同意下方的《用户使用协议》《隐私保护指引》等文件，再继续。");
    setNotice(null);
    setAgreeNudge(true);
    return false;
  };

  const submitLogin = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    setNotice(null);
    if (!requireAgree()) return;
    setBusy(true);
    try {
      onLoggedIn(await userLogin(email, password));
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const sendCode = async () => {
    setError(null);
    setNotice(null);
    setSending(true);
    try {
      if (mode === "reset") {
        await userSendResetCode(resetEmail);
      } else {
        await userSendCode(regEmail);
      }
      setCountdown(60);
    } catch (err) {
      setError(String(err));
    } finally {
      setSending(false);
    }
  };

  const submitRegister = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    setNotice(null);
    if (!requireAgree()) return;
    if (regPassword !== confirmPassword) {
      setError("两次输入的密码不一致");
      return;
    }
    setBusy(true);
    try {
      onLoggedIn(await userRegister(username, regEmail, regPassword, code));
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const submitReset = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    setNotice(null);
    if (newPassword !== confirmNewPassword) {
      setError("两次输入的密码不一致");
      return;
    }
    setBusy(true);
    try {
      await userResetPassword(resetEmail, newPassword, resetCode);
      // 重置成功后回到登录页，并把邮箱带过去，用户只需要输入新密码
      setMode("login");
      setEmail(resetEmail.trim());
      setPassword("");
      setResetCode("");
      setNewPassword("");
      setConfirmNewPassword("");
      setNotice("密码已重置，请用新密码登录");
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="app">
      <div className="login-screen">
        <div className="login-card">
          <h1 className="logo login-logo">青签</h1>
          <p className="tagline">课程签到与学习助手</p>

          {/* 重置密码是登录的子流程，此时两个 tab 都不高亮 */}
          <div className="login-tabs">
            <button
              type="button"
              className={`login-tab${mode === "login" ? " on" : ""}`}
              onClick={() => switchMode("login")}
            >
              登录
            </button>
            <button
              type="button"
              className={`login-tab${mode === "register" ? " on" : ""}`}
              onClick={() => switchMode("register")}
            >
              注册
            </button>
          </div>

          {error !== null && <div className="banner banner-error">{error}</div>}
          {notice !== null && <div className="banner banner-ok">{notice}</div>}

          {mode === "login" && (
            <form className="login-form" onSubmit={submitLogin}>
              <input
                className="input"
                type="email"
                name="email"
                placeholder="邮箱"
                autoComplete="username"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
              />
              <input
                className="input pw-mask"
                type="text"
                name="password"
                placeholder="密码"
                autoComplete="current-password"
                spellCheck={false}
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
              <button className="btn-primary" type="submit" disabled={busy}>
                {busy ? "登录中…" : "登录"}
              </button>
              <button
                className="login-forgot"
                type="button"
                onClick={() => switchMode("reset")}
              >
                忘记密码？
              </button>
            </form>
          )}

          {mode === "register" && (
            <form className="login-form" onSubmit={submitRegister}>
              <input
                className="input"
                type="text"
                name="username"
                placeholder="用户名"
                autoComplete="nickname"
                value={username}
                onChange={(e) => setUsername(e.target.value)}
              />
              <input
                className="input"
                type="email"
                name="regEmail"
                placeholder="邮箱（建议 QQ / 163 邮箱）"
                autoComplete="email"
                value={regEmail}
                onChange={(e) => setRegEmail(e.target.value)}
              />
              <p className="login-reset-tip">
                建议使用 QQ 邮箱、163、126 等国内邮箱注册；海外邮箱的验证码常被延迟或拦截。
              </p>
              {OVERSEAS_MAIL_DOMAINS.includes(mailDomain(regEmail)) && (
                <p className="login-mail-warn">
                  这是海外邮箱，验证码可能收不到。若一直没收到，请换国内邮箱重新注册。
                </p>
              )}
              <div className="login-code-row">
                <input
                  className="input"
                  type="text"
                  name="code"
                  placeholder="邮箱验证码"
                  autoComplete="one-time-code"
                  value={code}
                  onChange={(e) => setCode(e.target.value)}
                />
                <button
                  className="btn-code"
                  type="button"
                  disabled={sending || countdown > 0}
                  onClick={sendCode}
                >
                  {countdown > 0 ? `${countdown}s` : sending ? "发送中…" : "获取验证码"}
                </button>
              </div>
              <input
                className="input pw-mask"
                type="text"
                name="regPassword"
                placeholder="密码"
                autoComplete="new-password"
                spellCheck={false}
                value={regPassword}
                onChange={(e) => setRegPassword(e.target.value)}
              />
              <input
                className="input pw-mask"
                type="text"
                name="confirmPassword"
                placeholder="确认密码"
                autoComplete="new-password"
                spellCheck={false}
                value={confirmPassword}
                onChange={(e) => setConfirmPassword(e.target.value)}
              />
              <button className="btn-primary" type="submit" disabled={busy}>
                {busy ? "注册中…" : "注册并登录"}
              </button>
            </form>
          )}

          {mode === "reset" && (
            <form className="login-form" onSubmit={submitReset}>
              <p className="login-reset-tip">
                输入注册邮箱，我们会发送验证码用于重置密码
              </p>
              <input
                className="input"
                type="email"
                name="resetEmail"
                placeholder="注册邮箱"
                autoComplete="email"
                value={resetEmail}
                onChange={(e) => setResetEmail(e.target.value)}
              />
              <div className="login-code-row">
                <input
                  className="input"
                  type="text"
                  name="resetCode"
                  placeholder="邮箱验证码"
                  autoComplete="one-time-code"
                  value={resetCode}
                  onChange={(e) => setResetCode(e.target.value)}
                />
                <button
                  className="btn-code"
                  type="button"
                  disabled={sending || countdown > 0}
                  onClick={sendCode}
                >
                  {countdown > 0 ? `${countdown}s` : sending ? "发送中…" : "获取验证码"}
                </button>
              </div>
              <input
                className="input pw-mask"
                type="text"
                name="newPassword"
                placeholder="新密码"
                autoComplete="new-password"
                spellCheck={false}
                value={newPassword}
                onChange={(e) => setNewPassword(e.target.value)}
              />
              <input
                className="input pw-mask"
                type="text"
                name="confirmNewPassword"
                placeholder="确认新密码"
                autoComplete="new-password"
                spellCheck={false}
                value={confirmNewPassword}
                onChange={(e) => setConfirmNewPassword(e.target.value)}
              />
              <button className="btn-primary" type="submit" disabled={busy}>
                {busy ? "重置中…" : "重置密码"}
              </button>
              <button
                className="login-forgot"
                type="button"
                onClick={() => switchMode("login")}
              >
                返回登录
              </button>
            </form>
          )}

          {/* 协议行：圆点勾选 + 四份独立文档；未勾选时登录/注册会被拦下 */}
          <div className="login-agree">
            <span
              className={`login-agree-dot${agreed ? " on" : ""}${agreeNudge ? " nudge" : ""}`}
              role="checkbox"
              aria-checked={agreed}
              aria-label="我已阅读并同意用户使用协议、隐私保护指引等文件"
              tabIndex={0}
              onClick={toggleAgree}
              onKeyDown={(e) => {
                if (e.key === " " || e.key === "Enter") {
                  e.preventDefault();
                  toggleAgree();
                }
              }}
            />
            <span>
              我已阅读并同意
              {LEGAL_DOCS.map((doc, index) => (
                <span key={doc.key}>
                  {index > 0 && (
                    <span className="sep">
                      {index === LEGAL_DOCS.length - 1 ? "与" : "、"}
                    </span>
                  )}
                  <button
                    className="legal-link"
                    type="button"
                    onClick={() => setLegal(doc)}
                  >
                    《{doc.title}》
                  </button>
                </span>
              ))}
            </span>
          </div>
        </div>
      </div>

      {legal !== null && <LegalSheet doc={legal} onClose={() => setLegal(null)} />}
    </div>
  );
}
