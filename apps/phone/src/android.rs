//! Responsibility: Let the Android app call the phone library (JNI): `Native.start` and
//! `Native.call` of `io.github.komaseo.digitalwellbeing`.

use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;
use std::path::Path;

fn text(env: &mut JNIEnv, value: &JString) -> String {
    env.get_string(value)
        .map(|java_text| java_text.into())
        .unwrap_or_default()
}

fn answer(env: &mut JNIEnv, value: &str) -> jstring {
    env.new_string(value)
        .map(|java_text| java_text.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// `Native.start(dataDirectory, phoneName)`: an empty answer when it started, else the reason.
#[no_mangle]
pub extern "system" fn Java_io_github_komaseo_digitalwellbeing_Native_start<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data_directory: JString<'local>,
    phone_name: JString<'local>,
) -> jstring {
    let data_directory = text(&mut env, &data_directory);
    let phone_name = text(&mut env, &phone_name);
    let outcome = crate::start(Path::new(&data_directory), &phone_name).err();
    answer(&mut env, &outcome.unwrap_or_default())
}

/// `Native.call(method, paramsJson)`: `{"result": …}` or `{"error": "…"}`. It may wait for the
/// AI, so the app calls it off the main thread.
#[no_mangle]
pub extern "system" fn Java_io_github_komaseo_digitalwellbeing_Native_call<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    method: JString<'local>,
    params: JString<'local>,
) -> jstring {
    let method = text(&mut env, &method);
    let params = text(&mut env, &params);
    let reply = crate::call(&method, &params);
    answer(&mut env, &reply)
}
