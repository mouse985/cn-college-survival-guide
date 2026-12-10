/**
 * 返回键拦截器栈。
 *
 * 页面里临时浮层（地图选点、签到码弹窗）打开时把自己的关闭函数压栈，
 * 关闭时出栈。Android 物理返回键统一先问栈顶：栈顶处理了就不再做路由回退。
 * 这样“先关浮层、再退页面、最后退 App”的优先级只靠一个栈就能表达清楚。
 */
type BackHandler = () => void;

const handlers: BackHandler[] = [];

/** 压入一个返回拦截器，返回注销函数（组件卸载时调用） */
export function pushBackHandler(handler: BackHandler): () => void {
  handlers.push(handler);
  return () => {
    const index = handlers.lastIndexOf(handler);
    if (index !== -1) handlers.splice(index, 1);
  };
}

/** 交给栈顶拦截器处理；返回 true 表示这一次返回已被消费 */
export function runBackHandlers(): boolean {
  const top = handlers[handlers.length - 1];
  if (top === undefined) return false;
  top();
  return true;
}
