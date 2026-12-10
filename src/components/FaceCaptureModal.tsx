import { useEffect, useRef, useState } from "react";

interface Props {
  /** 为什么弹脸（只做提示，不影响流程） */
  reason: string;
  /** 官方校验进行中 */
  busy: boolean;
  /** 后端返回的比对失败原因 */
  error: string | null;
  onSubmit: (jpegBase64: string) => void;
  onCancel: () => void;
}

/**
 * 应用内人脸采集弹窗
 *
 * 摄像头直接由 WebView 的 getUserMedia 提供（Android 的 Tauri WebChromeClient
 * 负责申请 CAMERA 权限并放行 RESOURCE_VIDEO_CAPTURE）。拍照后只把 JPEG 的
 * base64 交给后端，由后端调用学习通官方上传/比对接口，前端不接触任何人脸逻辑。
 */
export default function FaceCaptureModal({
  reason,
  busy,
  error,
  onSubmit,
  onCancel,
}: Props) {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const [ready, setReady] = useState(false);
  const [cameraError, setCameraError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    const start = async () => {
      if (!navigator.mediaDevices?.getUserMedia) {
        setCameraError("当前 WebView 不支持 getUserMedia，无法打开摄像头");
        return;
      }
      try {
        const stream = await navigator.mediaDevices.getUserMedia({
          audio: false,
          video: { facingMode: "user", width: { ideal: 640 }, height: { ideal: 480 } },
        });
        if (cancelled) {
          stream.getTracks().forEach((t) => t.stop());
          return;
        }
        streamRef.current = stream;
        if (videoRef.current !== null) {
          videoRef.current.srcObject = stream;
          await videoRef.current.play();
          setReady(true);
        }
      } catch (e) {
        if (!cancelled) setCameraError(String(e));
      }
    };
    void start();
    return () => {
      cancelled = true;
      streamRef.current?.getTracks().forEach((t) => t.stop());
      streamRef.current = null;
    };
  }, []);

  const shoot = () => {
    const video = videoRef.current;
    const canvas = canvasRef.current;
    if (video === null || canvas === null || !ready) return;
    const width = video.videoWidth;
    const height = video.videoHeight;
    if (width === 0 || height === 0) {
      setCameraError("摄像头还没有出画面，请稍后再拍");
      return;
    }
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext("2d");
    if (ctx === null) {
      setCameraError("无法创建画布");
      return;
    }
    ctx.drawImage(video, 0, 0, width, height);
    const dataUrl = canvas.toDataURL("image/jpeg", 0.88);
    const comma = dataUrl.indexOf(",");
    if (comma < 0) {
      setCameraError("截图编码失败");
      return;
    }
    onSubmit(dataUrl.slice(comma + 1));
  };

  return (
    <div className="face-mask">
      <div className="face-modal">
        <div className="face-head">
          <div className="func-name">学习通官方人脸识别</div>
          <div className="func-sub">{reason}</div>
        </div>
        <div className="face-stage">
          <video ref={videoRef} className="face-video" playsInline muted />
          <canvas ref={canvasRef} style={{ display: "none" }} />
          {!ready && cameraError === null && <p className="hint">正在打开摄像头…</p>}
        </div>
        {cameraError !== null && (
          <div className="banner banner-error" style={{ margin: "0 0 12px" }}>
            {cameraError}
          </div>
        )}
        {error !== null && (
          <div className="banner banner-warn" style={{ margin: "0 0 12px" }}>
            {error}
          </div>
        )}
        <div className="face-actions">
          <button className="link" disabled={busy} onClick={onCancel}>
            取消
          </button>
          <button className="btn-primary" disabled={!ready || busy} onClick={shoot}>
            {busy ? "官方校验中…" : "拍照并识别"}
          </button>
        </div>
        <p className="hint" style={{ marginTop: 8 }}>
          请正对镜头、光线充足。照片只用于本次学习通官方人脸校验。
        </p>
      </div>
    </div>
  );
}
