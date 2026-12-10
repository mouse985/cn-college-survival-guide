import type { CSSProperties } from "react";

interface Props {
  /** 账号名（没有昵称时用 UID） */
  name: string;
  /** 副标题：凭证类型 / 错误原因 */
  sub: string;
  /** 凭证异常时整块变红 */
  broken?: boolean;
  /** 入场动画序号 */
  index?: number;
  onOpen?: () => void;
  onDelete?: () => void;
}

/** 正方形账号标签：点击进入账号信息页，右上角 × 删除本地凭证 */
export default function AccountTile({
  name,
  sub,
  broken = false,
  index = 0,
  onOpen,
  onDelete,
}: Props) {
  return (
    <div
      className={`tile${broken ? " is-broken" : ""}`}
      style={{ "--i": index } as CSSProperties}
    >
      <button className="tile-main" onClick={onOpen} disabled={onOpen === undefined}>
        <span className="tile-avatar">{broken ? "!" : name.slice(0, 2)}</span>
        <span className="tile-name">{name}</span>
        <span className="tile-sub">{sub}</span>
      </button>
      {onDelete !== undefined && (
        <button className="tile-del" onClick={onDelete} aria-label="删除账号">
          ×
        </button>
      )}
    </div>
  );
}
