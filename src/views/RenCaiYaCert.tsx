import { useCallback, useEffect, useMemo, useState } from "react";
import type {
  RenCaiYaCertCatalogItem,
  RenCaiYaCertification,
  RenCaiYaStatusOption,
} from "../types";
import {
  fillCertPage,
  getRenCaiYaCertCatalog,
  getRenCaiYaCertLevelOptions,
  getRenCaiYaCertifications,
  getRenCaiYaCertStatusOptions,
  listRenCaiYaAccounts,
  openRenCaiYaCertPage,
} from "../api";

const PAGE_SIZE = 20;
const WEB_BASE = "https://ims.rencaiya.vip";

/**
 * 人才呀 · 课程认证
 *
 * 两个数据源，语义完全不同：
 *
 * - 「全部认证」= `imsKcrz/listNoPage`，平台登记的所有认证。AI 广场右侧
 *   那张列表用的就是它，字段 agentId/name/introduction/agentIcon。
 * - 「我的认证」= `imsCourseTask/getCourseTasksfromstudent`（不带课程 ID），
 *   只包含老师已下发或我已经完成的，字段见 `RenCaiYaCertification`。
 *
 * 之前只做了后者，所以看到的都是「已完成 / 待完成」——那不是接口漏了数据，
 * 而是两张表本来就不是一回事。
 */
export default function RenCaiYaCert() {
  const [uid, setUid] = useState<string | null>(null);
  const [accountsLoaded, setAccountsLoaded] = useState(false);
  const [accountError, setAccountError] = useState<string | null>(null);
  const [mode, setMode] = useState<"all" | "mine">("all");

  // 「全部认证」目录
  const [catalog, setCatalog] = useState<RenCaiYaCertCatalogItem[]>([]);
  const [catalogLoading, setCatalogLoading] = useState(false);
  const [catalogError, setCatalogError] = useState<string | null>(null);
  const [catalogDraft, setCatalogDraft] = useState("");
  const [catalogName, setCatalogName] = useState("");
  const [level, setLevel] = useState("");
  // 正在打开的认证（防止连点开出两个网页容器）
  const [opening, setOpening] = useState<number | null>(null);
  // AI 填答：跑的过程中禁用按钮，跑完把逐题记录摊开给用户核对
  const [filling, setFilling] = useState(false);
  const [fillLog, setFillLog] = useState<string[]>([]);
  const [fillError, setFillError] = useState<string | null>(null);
  const [fillProblems, setFillProblems] = useState<string[]>([]);

  // 「我的认证」记录
  const [rows, setRows] = useState<RenCaiYaCertification[]>([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [keywordDraft, setKeywordDraft] = useState("");
  const [keyword, setKeyword] = useState("");
  const [status, setStatus] = useState("");
  const [page, setPage] = useState(1);

  // 两份字典：认证状态 / 难度等级
  const [statusOptions, setStatusOptions] = useState<RenCaiYaStatusOption[]>([]);
  const [levelOptions, setLevelOptions] = useState<RenCaiYaStatusOption[]>([]);

  useEffect(() => {
    let alive = true;
    listRenCaiYaAccounts()
      .then((list) => {
        if (!alive) return;
        const usable = list.find((a) => a.error === null);
        if (usable) {
          setUid(usable.uid);
        } else {
          // 全都带错误时把第一条原因带出来，比一句「没有账号」有用
          const broken = list.find((a) => a.error !== null);
          setAccountError(broken?.error ?? "没有可用的博思账号");
        }
      })
      .catch((e) => {
        if (alive) setAccountError(String(e));
      })
      .finally(() => {
        if (alive) setAccountsLoaded(true);
      });
    return () => {
      alive = false;
    };
  }, []);

  useEffect(() => {
    if (uid === null) return;
    let alive = true;
    // 字典拿不到不影响列表，只是筛选项为空
    getRenCaiYaCertStatusOptions(uid)
      .then((list) => alive && setStatusOptions(list))
      .catch(() => alive && setStatusOptions([]));
    getRenCaiYaCertLevelOptions(uid)
      .then((list) => alive && setLevelOptions(list))
      .catch(() => alive && setLevelOptions([]));
    return () => {
      alive = false;
    };
  }, [uid]);

  const loadCatalog = useCallback(async () => {
    if (uid === null || mode !== "all") return;
    setCatalogLoading(true);
    setCatalogError(null);
    try {
      const list = await getRenCaiYaCertCatalog(uid, {
        name: catalogName,
        level,
      });
      setCatalog(list);
    } catch (e) {
      setCatalogError(String(e));
      setCatalog([]);
    } finally {
      setCatalogLoading(false);
    }
  }, [uid, mode, catalogName, level]);

  const loadMine = useCallback(async () => {
    if (uid === null || mode !== "mine") return;
    setLoading(true);
    setError(null);
    try {
      const data = await getRenCaiYaCertifications(uid, {
        keyword,
        status,
        page,
        size: PAGE_SIZE,
      });
      // 与原页面一致：筛选后当前页越界（服务端返回空页）时自动退回上一页，
      // 否则用户会停在一个永远空白的分页上
      if (data.rows.length === 0 && page > 1) {
        setPage(page - 1);
        return;
      }
      setRows(data.rows);
      setTotal(data.total);
    } catch (e) {
      setError(String(e));
      setRows([]);
      setTotal(0);
    } finally {
      setLoading(false);
    }
  }, [uid, mode, keyword, status, page]);

  useEffect(() => {
    void loadCatalog();
  }, [loadCatalog]);

  useEffect(() => {
    void loadMine();
  }, [loadMine]);

  const statusText = useMemo(() => {
    const map = new Map(statusOptions.map((o) => [o.value, o.label]));
    return (row: RenCaiYaCertification) =>
      map.get(row.user_task_status) ?? row.user_task_status ?? "—";
  }, [statusOptions]);

  const pages = Math.max(1, Math.ceil(total / PAGE_SIZE));

  const submitCatalog = () => {
    const next = catalogDraft.trim();
    if (next === catalogName) void loadCatalog();
    else setCatalogName(next);
  };

  const resetCatalog = () => {
    setCatalogDraft("");
    setCatalogName("");
    setLevel("");
  };

  /**
   * 打开认证详情页
   *
   * 人脸核验由博思页面自己完成：青签只把登录态注入 WebView、放行摄像头，
   * 采集与比对都在官方页面上进行，不拍照、不上传、不调它的人脸接口。
   */
  const openCert = async (item: RenCaiYaCertCatalogItem) => {
    if (uid === null || opening !== null) return;
    setOpening(item.agent_id);
    setCatalogError(null);
    try {
      await openRenCaiYaCertPage(uid, item.agent_id);
    } catch (e) {
      setCatalogError(String(e));
    } finally {
      setOpening(null);
    }
  };

  /**
   * 给已经打开的认证页逐题填答
   *
   * 只填不交：点完选项就停，交卷留给用户在网页里自己点。
   * 认证窗口是独立 WebView，所以必须先手动打开一项再点这里。
   */
  const runFill = async () => {
    if (filling) return;
    setFilling(true);
    setFillLog([]);
    setFillError(null);
    setFillProblems([]);
    try {
      const report = await fillCertPage();
      setFillLog(report.log);
      setFillProblems(report.problems);
    } catch (e) {
      setFillError(String(e));
    } finally {
      setFilling(false);
    }
  };

  const submitMine = () => {
    const next = keywordDraft.trim();
    setPage(1);
    setKeyword(next);
    if (next === keyword) void loadMine();
  };

  const resetMine = () => {
    setKeywordDraft("");
    setKeyword("");
    setStatus("");
    setPage(1);
  };

  if (accountsLoaded && uid === null) {
    return (
      <div className="page">
        <div className="empty">
          <p>{accountError ?? "没有可用的博思账号"}</p>
        </div>
      </div>
    );
  }

  return (
    <div className="page">
      <header className="page-head sign-head">
        <div className="detail-title">
          <h1 className="logo logo-sm">课程认证</h1>
          <p className="tagline">
            {mode === "all"
              ? catalogLoading
                ? "加载中…"
                : `平台共 ${catalog.length} 项认证`
              : loading
                ? "加载中…"
                : `共 ${total} 条 · 第 ${page}/${pages} 页`}
          </p>
        </div>
      </header>

      <div className="cert-switch">
        <button
          type="button"
          className={`mini${mode === "all" ? " jade" : ""}`}
          onClick={() => setMode("all")}
        >
          全部认证
        </button>
        <button
          type="button"
          className={`mini${mode === "mine" ? " jade" : ""}`}
          onClick={() => setMode("mine")}
        >
          我的认证
        </button>
        <button
          type="button"
          className="mini"
          disabled={filling}
          onClick={() => void runFill()}
        >
          {filling ? "填答中…" : "AI 填答"}
        </button>
      </div>

      {fillError !== null && <p className="cert-error">{fillError}</p>}

      {fillProblems.length > 0 && (
        <div className="cert-error">
          <p>
            有 {fillProblems.length} 题和预期不一致，交卷前请人工核对：
          </p>
          {fillProblems.map((line, i) => (
            <p key={i}>{line}</p>
          ))}
        </div>
      )}

      {fillLog.length > 0 && (
        <div className="cert-fill-log">
          {fillLog.map((line, i) => (
            <p key={i}>{line}</p>
          ))}
        </div>
      )}

      {mode === "all" ? (
        <>
          <div className="cert-filter">
            <input
              className="input"
              value={catalogDraft}
              placeholder="搜索认证名称"
              onChange={(e) => setCatalogDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") submitCatalog();
              }}
            />
            <select
              className="input cert-select"
              value={level}
              onChange={(e) => setLevel(e.target.value)}
            >
              <option value="">全部等级</option>
              {levelOptions.map((o) => (
                <option key={o.value} value={o.value}>
                  {o.label || `等级 ${o.value}`}
                </option>
              ))}
            </select>
            <button className="mini jade" type="button" onClick={submitCatalog}>
              查询
            </button>
            <button className="mini" type="button" onClick={resetCatalog}>
              重置
            </button>
          </div>

          {catalogError !== null && (
            <p className="cert-error">{catalogError}</p>
          )}

          {!catalogLoading && catalog.length === 0 && catalogError === null && (
            <div className="empty">
              <p>没有符合条件的认证</p>
            </div>
          )}

          <div className="cert-list">
            {catalog.map((item) => {
              const icon = iconUrl(item.icon);
              const busy = opening === item.agent_id;
              return (
                <article
                  className="cert-card cert-row"
                  key={item.agent_id}
                  role="button"
                  tabIndex={0}
                  aria-busy={busy}
                  onClick={() => void openCert(item)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      void openCert(item);
                    }
                  }}
                >
                  {icon !== null ? (
                    <img className="cert-icon" src={icon} alt="" />
                  ) : (
                    <span className="cert-icon cert-icon-text">
                      {(item.name || "认").slice(0, 1)}
                    </span>
                  )}
                  <div className="cert-row-main">
                    <span className="cert-name">{item.name || "未命名认证"}</span>
                    <p className="cert-desc">
                      {item.introduction || "暂无介绍"}
                    </p>
                  </div>
                  <span className="cert-open">{busy ? "打开中" : "进入"}</span>
                </article>
              );
            })}
          </div>
        </>
      ) : (
        <>
          <div className="cert-filter">
            <input
              className="input"
              value={keywordDraft}
              placeholder="搜索认证名称 / 课程名称"
              onChange={(e) => setKeywordDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") submitMine();
              }}
            />
            <select
              className="input cert-select"
              value={status}
              onChange={(e) => {
                setStatus(e.target.value);
                setPage(1);
              }}
            >
              <option value="">全部状态</option>
              {statusOptions.map((o) => (
                <option key={o.value} value={o.value}>
                  {o.label || `状态 ${o.value}`}
                </option>
              ))}
            </select>
            <button className="mini jade" type="button" onClick={submitMine}>
              查询
            </button>
            <button className="mini" type="button" onClick={resetMine}>
              重置
            </button>
          </div>

          {error !== null && <p className="cert-error">{error}</p>}

          {!loading && rows.length === 0 && error === null && (
            <div className="empty">
              <p>没有符合条件的认证记录</p>
            </div>
          )}

          <div className="cert-list">
            {rows.map((row) => (
              <article className="cert-card" key={row.task_id}>
                <div className="cert-head">
                  <span className="cert-name">
                    {row.task_name || "未命名认证"}
                  </span>
                  <span className="cert-status">{statusText(row)}</span>
                </div>
                <dl className="cert-fields">
                  <div>
                    <dt>开课名称</dt>
                    <dd>{row.course_name || "—"}</dd>
                  </div>
                  <div>
                    <dt>认证模板</dt>
                    <dd>{row.template_name || "—"}</dd>
                  </div>
                  <div>
                    <dt>完成时间</dt>
                    <dd>{row.user_end_time || "—"}</dd>
                  </div>
                  <div>
                    <dt>发起人</dt>
                    <dd>{row.create_by || "—"}</dd>
                  </div>
                  <div>
                    <dt>最高分</dt>
                    <dd>{row.score ?? "—"}</dd>
                  </div>
                </dl>
              </article>
            ))}
          </div>

          {pages > 1 && (
            <div className="cert-pager">
              <button
                className="mini"
                type="button"
                disabled={page <= 1 || loading}
                onClick={() => setPage((p) => Math.max(1, p - 1))}
              >
                上一页
              </button>
              <span className="cert-page-num">
                {page} / {pages}
              </span>
              <button
                className="mini"
                type="button"
                disabled={page >= pages || loading}
                onClick={() => setPage((p) => Math.min(pages, p + 1))}
              >
                下一页
              </button>
            </div>
          )}
        </>
      )}
    </div>
  );
}

/**
 * 图标地址归一化
 *
 * 平台下发的 `agentIcon` 可能是完整 URL、data URI，也可能是 `/assets/...`
 * 这种相对路径；相对路径要拼到博思主站上，否则 WebView 里会 404。
 */
function iconUrl(icon: string): string | null {
  if (!icon) return null;
  if (/^(https?:|data:|blob:)/.test(icon)) return icon;
  return `${WEB_BASE}${icon.startsWith("/") ? "" : "/"}${icon}`;
}
