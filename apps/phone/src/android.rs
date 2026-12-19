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

/// `Native.screen(report)`: what the app check sees now (see [`crate::screen::report`]).
#[no_mangle]
pub extern "system" fn Java_io_github_komaseo_digitalwellbeing_Native_screen<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    report: JString<'local>,
) -> jstring {
    let report = text(&mut env, &report);
    let reply = crate::screen::report(&report);
    answer(&mut env, &reply)
}

/// `Native.screenPoll()`: what the app check should do now (see [`crate::screen::poll`]).
#[no_mangle]
pub extern "system" fn Java_io_github_komaseo_digitalwellbeing_Native_screenPoll<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> jstring {
    let reply = crate::screen::poll();
    answer(&mut env, &reply)
}

/// `Native.screenshot(rgba, width, height)`: the screenshot the window check asked for.
#[no_mangle]
pub extern "system" fn Java_io_github_komaseo_digitalwellbeing_Native_screenshot<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    rgba: jni::objects::JByteArray<'local>,
    width: jni::sys::jint,
    height: jni::sys::jint,
) {
    let bytes = env.convert_byte_array(&rgba).unwrap_or_default();
    crate::screen::deliver_screenshot(bytes, width.max(0) as u32, height.max(0) as u32);
}
