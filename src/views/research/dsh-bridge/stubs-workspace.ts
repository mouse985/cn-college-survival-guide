export const workspaceTitleOf = (path: string) => String(path ?? '').split(/[\\/]/).filter(Boolean).pop() ?? ''
export const pathPartsOf = (path: string): { directory: string; name: string } => {
  const parts = String(path ?? '').split(/[\\/]/).filter(Boolean)
  const name = parts.pop() ?? ''
  return { directory: parts.join('/'), name }
}
export const fileAddressFor = (_sessionId: string, _workspace: string | undefined, path: string): string => path
export const isAbsoluteWorkspacePath = (path: string) => /^([a-zA-Z]:[\\/]|\/)/.test(String(path ?? ''))
export const resolveWorkspacePath = (_root: string, path: string) => path
