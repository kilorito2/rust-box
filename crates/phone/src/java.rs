//! What Java calls. Nothing here may panic across the border.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use jni::JNIEnv;
use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{jint, jstring};

use crate::{Phone, read_code};

static PHONE: OnceLock<Result<Phone, String>> = OnceLock::new();

/// Returns `=` and the answer, or `!` and what went wrong.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_rustbox_Engine_call<'a>(mut env: JNIEnv<'a>, _: JClass<'a>, what: JString<'a>, ask: JString<'a>) -> jstring {
    let read = |env: &mut JNIEnv, text: &JString| env.get_string(text).map(String::from).map_err(|e| e.to_string());
    let result = read(&mut env, &what).and_then(|what| Ok((what, read(&mut env, &ask)?))).and_then(|(what, ask)| {
        let phone = PHONE.get_or_init(|| Phone::new().map_err(|e| e.to_string())).as_ref().map_err(Clone::clone)?;
        catch_unwind(AssertUnwindSafe(|| phone.call(&what, &ask))).unwrap_or_else(|_| Err("internal error".into()))
    });
    let text = result.map_or_else(|e| format!("!{e}"), |v| format!("={v}"));
    env.new_string(text).map_or(std::ptr::null_mut(), JString::into_raw)
}

/// The text of the code in a picture, or `null`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_rustbox_Engine_readCode<'a>(
    env: JNIEnv<'a>,
    _: JClass<'a>,
    gray: JByteArray<'a>,
    width: jint,
    height: jint,
    stride: jint,
) -> jstring {
    let size = |n: jint| usize::try_from(n).unwrap_or(0);
    let found = env.convert_byte_array(&gray).ok().and_then(|gray| catch_unwind(|| read_code(&gray, size(width), size(height), size(stride))).ok().flatten());
    found.and_then(|text| env.new_string(text).ok()).map_or(std::ptr::null_mut(), JString::into_raw)
}
