//! 临时探针：用与应用**同一个** reqwest 客户端走完整解析链。
//! 跑法：`cargo run --example txprobe`
//!   阶段 1：GET jiexi.php 取 time/key（3 轮）
//!   阶段 2：POST api.php 拿密文（5 轮，模拟连点，看是否限流）
use std::time::Duration;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
const API: &str = "https://api-api.789jiexi.net";
const PAGE: &str = "https://v.qq.com/x/cover/mzc00200whsp9r6/w0047o2kopn.html";

fn main() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    rt.block_on(async {
        let c = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(8))
            .user_agent(UA)
            .http1_only()
            .tcp_keepalive(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(15))
            .build()
            .expect("client");

        println!("== 阶段 1：GET /jiexi.php ==");
        let mut time = String::new();
        let mut key = String::new();
        for i in 0..3 {
            match c
                .get(format!("{API}/jiexi.php"))
                .query(&[("url", PAGE)])
                .header("Referer", "https://jx.m3u8.tv/")
                .send()
                .await
            {
                Ok(r) => {
                    let st = r.status();
                    let body = r.text().await.unwrap_or_default();
                    let re_t = regex::Regex::new(r#""time"\s*:\s*"?(\d+)"#).unwrap();
                    let re_k = regex::Regex::new(r#""key"\s*:\s*"([0-9a-fA-F]+)""#).unwrap();
                    time = re_t
                        .captures(&body)
                        .map(|m| m[1].to_string())
                        .unwrap_or_default();
                    key = re_k
                        .captures(&body)
                        .map(|m| m[1].to_string())
                        .unwrap_or_default();
                    println!(
                        "  round{}: st={st} len={} time={} key={}",
                        i + 1,
                        body.len(),
                        if time.is_empty() { "-" } else { &time },
                        if key.is_empty() { "-" } else { &key }
                    );
                }
                Err(e) => println!("  round{}: ERR {e}", i + 1),
            }
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        if time.is_empty() || key.is_empty() {
            println!("  拿不到 time/key，后续跳过");
            return;
        }

        println!("== 阶段 2：POST /api.php（连打 5 次） ==");
        for i in 0..5 {
            let r = c
                .post(format!("{API}/api.php"))
                .header("Referer", "https://api-api.789jiexi.net/")
                .form(&[("url", PAGE), ("time", time.as_str()), ("key", key.as_str())])
                .send()
                .await;
            match r {
                Ok(resp) => {
                    let st = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    let v: serde_json::Value =
                        serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
                    let code = v.get("code").map(|x| x.to_string()).unwrap_or_default();
                    let ty = v
                        .get("type")
                        .and_then(|x| x.as_str())
                        .unwrap_or("-")
                        .to_string();
                    let cipher_len = v
                        .get("url")
                        .and_then(|x| x.as_str())
                        .map(|s| s.len())
                        .unwrap_or(0);
                    let msg = v
                        .get("msg")
                        .and_then(|x| x.as_str())
                        .unwrap_or("-")
                        .to_string();
                    println!(
                        "  #{i}: st={st} code={code} type={ty} cipher={cipher_len}B msg={msg}"
                    );
                }
                Err(e) => println!("  #{i}: ERR {e}"),
            }
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
    });
}
