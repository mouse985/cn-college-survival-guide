declare module '@deepseek-ai/cordis' {
  export interface Context {
    get(name: string): any
    inject(deps: any, callback: (ctx: Context) => any): any
    effect(fn: () => any): any
    locale?: any
    slots?: any
  }
}

declare module '@deepseek-ai/dsh-session-projection' {}

declare module '@deepseek-ai/dsh-session-projection/types' {
  export interface SessionProjectionMap {}
  export interface SessionProjectionStateMap {}
}

declare module '@deepseek-ai/dsh-session' {
  export type SessionEvent<T = any> = any
  export type SessionHeader = any
  export function deriveEventMessage(...args: any[]): any
}

declare module 'zod' {
  export class z {
    static object: (...args: any[]) => any
    static number: (...args: any[]) => any
    static string: (...args: any[]) => any
    static array: (...args: any[]) => any
    static boolean: (...args: any[]) => any
    static enum: (...args: any[]) => any
    static union: (...args: any[]) => any
    static literal: (...args: any[]) => any
    static record: (...args: any[]) => any
    static unknown: (...args: any[]) => any
    static any: (...args: any[]) => any
    static nullable: (...args: any[]) => any
    static optional: (...args: any[]) => any
  }
  export namespace z {
    export type infer<T> = any
    export type input<T> = any
    export type output<T> = any
    export type ZodType<T = any> = any
    export type ZodObject<T = any> = any
    export type ZodArray<T = any> = any
    export type ZodString = any
    export type ZodNumber = any
    export type ZodBoolean = any
    export type ZodUnion<T = any> = any
    export type ZodLiteral<T = any> = any
    export type ZodEnum<T = any> = any
    export type ZodRecord<T = any> = any
    export type ZodOptional<T = any> = any
    export type ZodNullable<T = any> = any
    export type ZodUnknown = any
    export type ZodAny = any
  }
}

declare module '@deepseek-ai/schemastery' {
  export default class Schema {
    static object: (...args: any[]) => any
    static number: (...args: any[]) => any
    static string: (...args: any[]) => any
    static array: (...args: any[]) => any
    static boolean: (...args: any[]) => any
    static union: (...args: any[]) => any
  }
}

declare module 'node:fs' {
  const fs: any
  export default fs
  export function readFileSync(...args: any[]): any
  export function existsSync(...args: any[]): any
  export function writeFileSync(...args: any[]): any
  export function mkdirSync(...args: any[]): any
  export function readdirSync(...args: any[]): any
}
declare module 'node:fs/promises' {
  const fs: any
  export default fs
  export const mkdir: (...args: any[]) => any
  export const readFile: (...args: any[]) => any
  export const rename: (...args: any[]) => any
  export const writeFile: (...args: any[]) => any
  export const readdir: (...args: any[]) => any
}
declare module 'node:os' {
  const os: any
  export default os
  export function homedir(): string
}
declare module 'node:url' {
  const url: any
  export default url
  export function fileURLToPath(...args: any[]): string
}
declare module 'node:path' {
  const path: any
  export default path
  export function dirname(...args: any[]): string
  export function join(...args: any[]): string
  export function resolve(...args: any[]): string
}
declare const process: any
