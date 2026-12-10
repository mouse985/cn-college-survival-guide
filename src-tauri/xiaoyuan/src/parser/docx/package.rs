//! docx 包访问：docx 就是 zip，正文在 `word/document.xml`，
//! 图片关系在 `word/_rels/document.xml.rels`（rId → media 路径）。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use zip::result::ZipError;
use zip::ZipArchive;

use crate::{Error, Result};

pub struct Package {
    archive: ZipArchive<File>,
    /// rId → 包内路径（例如 `word/media/image1.png`）
    media: HashMap<String, String>,
}

impl Package {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| crate::error::io(path, e))?;
        let archive = ZipArchive::new(file)
            .map_err(|e| Error::Parse(format!("{} 不是有效的 docx（zip 打开失败）: {e}", path.display())))?;
        let mut package = Self {
            archive,
            media: HashMap::new(),
        };

        if let Some(text) = package.read_string_opt("word/_rels/document.xml.rels")? {
            let rels = super::xml::parse(&text)?;
            for rel in rels.children_named("Relationship") {
                let (Some(id), Some(target)) = (rel.attr("Id"), rel.attr("Target")) else {
                    continue;
                };
                package
                    .media
                    .insert(id.to_owned(), resolve("word", target));
            }
        }
        Ok(package)
    }

    pub fn read_string(&mut self, name: &str) -> Result<String> {
        let bytes = self.read_bytes(name)?;
        String::from_utf8(bytes)
            .map_err(|e| Error::Parse(format!("{name} 不是 UTF-8: {e}")))
    }

    pub fn read_string_opt(&mut self, name: &str) -> Result<Option<String>> {
        match self.read_bytes_opt(name)? {
            Some(bytes) => {
                let text = String::from_utf8(bytes)
                    .map_err(|e| Error::Parse(format!("{name} 不是 UTF-8: {e}")))?;
                Ok(Some(text))
            }
            None => Ok(None),
        }
    }

    pub fn read_bytes(&mut self, name: &str) -> Result<Vec<u8>> {
        self.read_bytes_opt(name)?.ok_or_else(|| {
            Error::Parse(format!("docx 缺少 {name}"))
        })
    }

    fn read_bytes_opt(&mut self, name: &str) -> Result<Option<Vec<u8>>> {
        match self.archive.by_name(name) {
            Ok(mut file) => {
                let mut buffer = Vec::new();
                file.read_to_end(&mut buffer)
                    .map_err(|e| Error::Parse(format!("读取 {name} 失败: {e}")))?;
                Ok(Some(buffer))
            }
            Err(ZipError::FileNotFound) => Ok(None),
            Err(error) => Err(Error::Parse(format!("读取 {name} 失败: {error}"))),
        }
    }

    /// `r:embed` 对应的包内路径。
    pub fn media_path(&self, rid: &str) -> Option<&str> {
        self.media.get(rid).map(|path| path.as_str())
    }

    pub fn read_media(&mut self, rid: &str) -> Result<Vec<u8>> {
        let path = self
            .media_path(rid)
            .ok_or_else(|| Error::Parse(format!("图片关系 {rid} 不存在")))?
            .to_owned();
        self.read_bytes(&path)
    }

    pub fn read_media_path(&mut self, path: &str) -> Result<Vec<u8>> {
        self.read_bytes(path)
    }
}

/// 把关系里的相对 Target 解析成包内绝对路径。
/// `..` 向上一级，`/` 开头视为包根，空段与 `.` 忽略。
fn resolve(base_dir: &str, target: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !target.starts_with('/') && !base_dir.is_empty() {
        parts.extend(base_dir.split('/').filter(|part| !part.is_empty()));
    }
    for segment in target.trim_start_matches('/').split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}
