//! Android platform setup only. Matrix commands still enter through UniFFI.
use jni::{
    EnvUnowned, errors::ThrowRuntimeExAndDefault, jni_mangle,
    objects::{JClass, JObject},
};
use std::sync::atomic::{AtomicBool, Ordering};

static READY: AtomicBool = AtomicBool::new(false);

pub(super) fn ready() -> bool {
    READY.load(Ordering::Acquire)
}

// Called from the application class loader before any Matrix HTTPS request.
// Keep the process context, never an Activity or user credentials.
#[jni_mangle("org.thematrix.sdk.AndroidTls", "initializeNative")]
pub fn initialize<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    context: JObject<'local>,
) {
    env.with_env(|env| {
        rustls_platform_verifier::android::init_with_env(env, context)?;
        READY.store(true, Ordering::Release);
        Ok::<(), jni::errors::Error>(())
    })
    .resolve::<ThrowRuntimeExAndDefault>();
}
