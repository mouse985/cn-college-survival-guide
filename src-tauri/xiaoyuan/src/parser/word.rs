//! Word 文档 → PDF：走本机 Word 的 COM 自动化，版面和实验用的 source.pdf 同源。
//!
//! 用晚绑定（IDispatch）而不是类型库：Office 不提供 Rust 绑定，晚绑定只需
//! ProgID + 成员名，Office 版本差异由 Word 自己解析。Word 能打开的格式
//! （docx / doc / rtf / odt / txt / wps）都由它统一转成 PDF，再交给 MuPDF。

use std::path::Path;

use crate::Result;

#[cfg(windows)]
pub fn to_pdf(input: &Path, out_pdf: &Path) -> Result<()> {
    imp::to_pdf(input, out_pdf)
}

#[cfg(not(windows))]
pub fn to_pdf(_input: &Path, _out_pdf: &Path) -> Result<()> {
    Err(crate::Error::Word(
        "文档 → PDF 依赖 Word COM，目前只支持 Windows".to_owned(),
    ))
}

#[cfg(windows)]
mod imp {
    use std::mem::ManuallyDrop;
    use std::path::Path;

    use windows::core::{BSTR, GUID, PCWSTR};
    use windows::Win32::Foundation::VARIANT_BOOL;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSIDFromProgID, CLSCTX_LOCAL_SERVER,
        COINIT_APARTMENTTHREADED, DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET,
        DISPATCH_PROPERTYPUT, DISPPARAMS, IDispatch,
    };
    use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4};

    use crate::{Error, Result};

    const DISPID_PROPERTYPUT: i32 = -3;
    const WD_FORMAT_PDF: i32 = 17;

    fn empty() -> VARIANT {
        unsafe { std::mem::zeroed() }
    }

    fn i4(value: i32) -> VARIANT {
        let mut variant = empty();
        unsafe {
            let inner = &mut *variant.Anonymous.Anonymous;
            inner.vt = VT_I4;
            inner.Anonymous.lVal = value;
        }
        variant
    }

    fn boolean(value: bool) -> VARIANT {
        let mut variant = empty();
        unsafe {
            let inner = &mut *variant.Anonymous.Anonymous;
            inner.vt = VT_BOOL;
            inner.Anonymous.boolVal = VARIANT_BOOL(if value { -1 } else { 0 });
        }
        variant
    }

    fn bstr(value: &str) -> VARIANT {
        let mut variant = empty();
        unsafe {
            let inner = &mut *variant.Anonymous.Anonymous;
            inner.vt = VT_BSTR;
            inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(value));
        }
        variant
    }

    /// 取成员 DISPID（名 → 编号），失败说明 Word 版本里没有这个成员。
    unsafe fn dispid_of(object: &IDispatch, name: &str) -> Result<i32> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut dispid = 0i32;
        unsafe {
            object
                .GetIDsOfNames(&GUID::zeroed(), &PCWSTR(wide.as_ptr()), 1, 0, &mut dispid)
                .map_err(|e| Error::Word(format!("取 {name} 的 DISPID 失败: {e}")))?;
        }
        Ok(dispid)
    }

    unsafe fn invoke(
        object: &IDispatch,
        name: &str,
        flags: DISPATCH_FLAGS,
        args: Vec<VARIANT>,
    ) -> Result<VARIANT> {
        let dispid = unsafe { dispid_of(object, name)? };
        let mut argv: Vec<VARIANT> = args.into_iter().rev().collect();
        let mut named = DISPID_PROPERTYPUT;
        let params = DISPPARAMS {
            rgvarg: argv.as_mut_ptr(),
            rgdispidNamedArgs: if flags == DISPATCH_PROPERTYPUT {
                &mut named
            } else {
                std::ptr::null_mut()
            },
            cArgs: argv.len() as u32,
            cNamedArgs: if flags == DISPATCH_PROPERTYPUT { 1 } else { 0 },
        };
        let mut result = empty();
        unsafe {
            object
                .Invoke(
                    dispid,
                    &GUID::zeroed(),
                    0,
                    flags,
                    &params,
                    Some(&mut result as *mut VARIANT),
                    None,
                    None,
                )
                .map_err(|e| Error::Word(format!("调用 {name} 失败: {e}")))?;
        }
        Ok(result)
    }

    unsafe fn get(object: &IDispatch, name: &str) -> Result<VARIANT> {
        unsafe { invoke(object, name, DISPATCH_PROPERTYGET, Vec::new()) }
    }

    unsafe fn call(object: &IDispatch, name: &str, args: Vec<VARIANT>) -> Result<VARIANT> {
        unsafe { invoke(object, name, DISPATCH_METHOD, args) }
    }

    unsafe fn put(object: &IDispatch, name: &str, value: VARIANT) -> Result<()> {
        unsafe { invoke(object, name, DISPATCH_PROPERTYPUT, vec![value])? };
        Ok(())
    }

    unsafe fn as_dispatch(variant: &VARIANT) -> Result<IDispatch> {
        let slot = unsafe { &variant.Anonymous.Anonymous.Anonymous.pdispVal };
        match &**slot {
            Some(value) => Ok(value.clone()),
            None => Err(Error::Word("Word 返回了空对象".to_owned())),
        }
    }

    pub fn to_pdf(input: &Path, out_pdf: &Path) -> Result<()> {
        unsafe {
            // 已经在别的套间初始化过时返回 RPC_E_CHANGED_MODE，这里不把它当失败：
            // 晚绑定调用本身不依赖套间模型。
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

            let outcome = (|| -> Result<()> {
                let progid: Vec<u16> =
                    "Word.Application\0".encode_utf16().collect();
                let clsid = CLSIDFromProgID(PCWSTR(progid.as_ptr()))
                    .map_err(|e| Error::Word(format!("找不到 Word.Application: {e}")))?;
                let app: IDispatch = CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER)
                    .map_err(|e| Error::Word(format!("启动 Word 失败: {e}")))?;

                let result = (|| -> Result<()> {
                    put(&app, "Visible", boolean(false))?;
                    put(&app, "DisplayAlerts", i4(0))?;

                    let documents = as_dispatch(&get(&app, "Documents")?)?;
                    let document = as_dispatch(&call(
                        &documents,
                        "Open",
                        vec![bstr(&input.to_string_lossy())],
                    )?)?;
                    call(
                        &document,
                        "SaveAs2",
                        vec![bstr(&out_pdf.to_string_lossy()), i4(WD_FORMAT_PDF)],
                    )?;
                    call(&document, "Close", vec![i4(0)])?;
                    Ok(())
                })();

                // 无论成败都退出 Word，避免留下后台 WINWORD.EXE
                let _ = call(&app, "Quit", vec![i4(0)]);
                result
            })();

            CoUninitialize();
            outcome?;
        }

        if !out_pdf.exists() {
            return Err(Error::Word(format!(
                "Word 没有生成 {}",
                out_pdf.display()
            )));
        }
        Ok(())
    }
}
