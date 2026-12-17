import React from 'react'

export type IconProps = { size?: number; className?: string; style?: React.CSSProperties; [key: string]: any }
export type HighlightSpan = { text: string; cls?: string; style?: React.CSSProperties; [key: string]: any }
export type CodeHighlighter = (code: string) => HighlightSpan[][] | undefined
export interface JsonTreeLabels {
  copyValue: string
  copyJson: string
  copyPath: string
  copyPrettyJson: string
  copyCompactJson: string
  copied: string
  copyFailed: string
  collapseNode: string
  expandNode: string
  copyButtonTitle: (action: string) => string
  [key: string]: unknown
}

const Icon = (props: any) => React.createElement('span', { ...props, style: { display: 'inline-flex', width: props?.size ?? 12, height: props?.size ?? 12, alignItems: 'center', justifyContent: 'center', ...(props?.style ?? {}) } }, '◆')

export const IconAgentPresetOutlineRegular = Icon
export const IconChecklistOutlineRegular = Icon
export const IconPanelLeftOutlineRegular = Icon
export const IconQueueOutlineRegular = Icon
export const IconRightUpOutlineRegular = Icon
export const IconUsersOutlineRegular = Icon
export const IconBranchOutlineRegular = Icon
export const IconPlusOutlineRegular = Icon
export const IconCheckOutlineRegular = Icon
export const IconCopyOutlineRegular = Icon
export const IconCloseOutlineRegular = Icon
export const IconSettingsOutlineMedium = Icon
export const IconChevronDownOutlineMedium = Icon
export const IconChevronUpOutlineMedium = Icon
export const IconChevronRightOutlineRegular = Icon
export const IconChevronUpOutlineRegular = Icon
export const IconSearchOutlineRegular = Icon
export const IconShareOutlineRegular = Icon
export const IconDataOutlineRegular = Icon
export const IconDatabaseOutlineRegular = Icon
export const IconClockOutlineRegular = Icon
export const IconGaugeOutlineRegular = Icon
export const IconBrowseOutlineRegular = Icon
export const IconFlatListOutlineRegular = Icon
export const IconCompareSplitOutlineRegular = Icon
export const IconFolderOpenOutlineRegular = Icon
export const IconWorkspaceTreeOutlineRegular = Icon
export const IconApiOutlineRegular = Icon
export const IconPluginPinwheelOutlineRegular = Icon
export const IconSkillOutlineRegular = Icon
export const IconSparkleRegular = Icon

export const StateDot = (props: any) => React.createElement('span', { ...props, style: { display: 'inline-block', width: props?.size ?? 8, height: props?.size ?? 8, borderRadius: '50%', background: 'var(--dsw-alias-state-success-primary)', ...(props?.style ?? {}) } })

export const Tooltip = (props: any) => React.createElement(React.Fragment, null, props.children)
export const Menu = () => null
export const MarkdownText = (props: any) => React.createElement('div', { className: props.className }, String(props.text ?? ''))
export const JsonTree = (props: any) => React.createElement('pre', { className: props.className }, JSON.stringify(props.data, null, 2))
export const writeClipboard = async (text: string) => { try { await navigator.clipboard.writeText(text); return true } catch { return false } }
export const isBehindModal = () => false
export const observeComposition = (_doc: Document) => ({
  guards: (_event: KeyboardEvent) => false,
  dispose: () => {},
})
export const useCodeHighlighter = (_lang?: string) => (text: string): HighlightSpan[][] => [[{ text, cls: '' }]]
export const useDismissOnOutsidePointer = (..._args: any[]) => {}
export const FileTypeIcon = Icon
