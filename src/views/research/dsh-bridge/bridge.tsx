import { makeContextView } from '../dsh-context/src/client/components/contextView'
import { makeOverviewPanel } from '../dsh-context/src/client/components/overviewPanel'
import { makeAgentHeads } from '../dsh-context/src/client/agentHeads'
import { createContextSettings } from '../dsh-context/src/client/settings'
import { makeViewKit } from '../dsh-context/src/client/viewkit'
import { DICT_ZH } from '../dsh-context/src/client/i18nZh'
import type { Translate } from '../dsh-context/src/client/i18n'

import '../dsh-context/src/client/styles/base.css'
import '../dsh-context/src/client/styles/stats.css'
import '../dsh-context/src/client/styles/jump.css'
import '../dsh-context/src/client/styles/settings.css'
import '../dsh-context/src/client/styles/stackedBar.css'
import '../dsh-context/src/client/styles/timelineChart.css'
import '../dsh-context/src/client/styles/timelineMilestone.css'
import '../dsh-context/src/client/styles/requestDetail.css'
import '../dsh-context/src/client/styles/events.css'
import '../dsh-context/src/client/styles/fileCard.css'
import '../dsh-context/src/client/styles/commandPanel.css'
import '../dsh-context/src/client/styles/modal.css'
import '../dsh-context/src/client/styles/browser.css'
import '../dsh-context/src/client/styles/detailSections.css'
import '../dsh-context/src/client/styles/attachments.css'
import '../dsh-context/src/client/styles/agentGraph.css'
import '../dsh-context/src/client/styles/fleet.css'
import '../dsh-context/src/client/styles/pulse.css'
import '../dsh-context/src/client/styles/overview.css'
import '../dsh-context/src/client/styles/contextPanel.css'
import '../dsh-context/src/client/styles/dateRange.css'
import '../dsh-context/src/client/styles/recom.css'
import './bridge.css'

export const t: Translate = (key, params) => {
  let s = (DICT_ZH as Record<string, string>)[key] ?? key
  if (params) for (const k in params) s = s.replace(`{${k}}`, String(params[k]))
  return s
}

export class FakeLocale {
  active = 'zh'
  register() { return () => {} }
  bind() { return t }
  getLocale() { return { active: this.active } }
  subscribe() { return () => {} }
}

export class FakeCtx {
  locale = new FakeLocale()
  slots = { inject: (_name: string, cb: () => unknown) => cb(), register: () => () => {} }
  private services = new Map<string, unknown>()
  get(name: string) { return this.services.get(name) }
  inject(_deps: string[] | Record<string, unknown>, _cb: (ctx: FakeCtx) => unknown) { return { dispose: async () => {} } }
  effect(fn: () => unknown) { const d = fn(); return typeof d === 'function' ? d : () => {} }
}

const ctx = new FakeCtx()
const kit = makeViewKit(t)
const settings = createContextSettings()
const heads = makeAgentHeads()

export const DshContextView = makeContextView(ctx as never, kit, settings, heads)
export const DshOverviewPanel = makeOverviewPanel(ctx as never, kit, settings)
