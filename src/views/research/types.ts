import type { ResearchSummary } from "../../types";

/** 科研助手顶层工作区视图 */
export type ResearchViewKey = "chat" | "context" | "research" | "graph";

/** 科研面板内的定位目标：洞察列 / 知识库列 */
export type ResearchPanelTarget = "insight" | "knowledge";

/** 一次工具调用在过程轨迹里的一行 */
export interface ResearchTraceItemView {
  name: string;
  brief: string;
  ok: boolean;
  running?: boolean;
}

/** 一个轮次 = 一次模型响应：叙述段 + 过程轨迹 + 正文 */
export interface ResearchTurnView {
  round: number;
  notes: string[];
  trace: ResearchTraceItemView[];
  text: string;
  open?: boolean;
}

/** 上下文统计条（Context 事件） */
export interface ResearchCtxStats {
  round: number;
  stage: string;
  tool_calls: number;
  tokens_est: number;
  budget_tokens: number;
  model_context_window: number;
  compressed: number;
}

/** 科研洞察 / 综合面板消费的当前会话真实数据 */
export interface ResearchSessionView {
  sessionId: string | null;
  title: string;
  need: string | null;
  turns: ResearchTurnView[];
  summary: string | null;
  summaryData: ResearchSummary | null;
  error: string | null;
  running: boolean;
  ctx: ResearchCtxStats | null;
}

/** 跳转目标选项：知识库列滚动、文档定位、图谱定位 */
export interface ResearchNavigateOptions {
  researchTarget?: ResearchPanelTarget;
  docId?: string | null;
  chunkId?: string | null;
  graphNodeId?: string | null;
}
