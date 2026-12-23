//! Windows native llama.cpp adapter backed by CRAI's versioned C ABI bridge.
//! The bridge owns llama.cpp model/context objects; Rust owns only opaque handles.
use crazy_ai_runtime_core::{
    BackendCapabilities, BackendError, BackendFuture, BackendKind, CancellationFlag,
    ExecutionStats, GenerationEvent, GenerationRequest, InferenceBackend, ModelSpec, TokenSink,
};
use std::{
    collections::HashMap,
    ffi::{c_char, c_void, CStr, CString},
    ptr,
    sync::{Arc, Mutex},
    time::Instant,
};

type VersionFn = unsafe extern "C" fn() -> *const c_char;
type ModelLoadFn = unsafe extern "C" fn(*const c_char, i32) -> *mut c_void;
type ModelFreeFn = unsafe extern "C" fn(*mut c_void);
type ContextCreateFn = unsafe extern "C" fn(*mut c_void, u32, i32) -> *mut c_void;
type ContextFreeFn = unsafe extern "C" fn(*mut c_void);
type TokenCallback = unsafe extern "C" fn(*const c_char, u32, *mut c_void) -> i32;
type CancelCallback = unsafe extern "C" fn(*mut c_void) -> i32;
type GenerateFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    u32,
    *mut c_char,
    u32,
    *mut u32,
    *mut u32,
    *mut u32,
    Option<TokenCallback>,
    Option<CancelCallback>,
    *mut c_void,
) -> i32;

#[link(name = "Kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

struct NativeApi {
    module: *mut c_void,
    model_load: ModelLoadFn,
    model_free: ModelFreeFn,
    context_create: ContextCreateFn,
    context_free: ContextFreeFn,
    generate: GenerateFn,
}
unsafe impl Send for NativeApi {}
unsafe impl Sync for NativeApi {}
impl Drop for NativeApi {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.module);
        }
    }
}

unsafe fn symbol<T: Copy>(module: *mut c_void, name: &'static [u8]) -> Result<T, BackendError> {
    let address = GetProcAddress(module, name.as_ptr().cast());
    if address.is_null() {
        return Err(BackendError::new(format!(
            "CRAI llama bridge is missing export {}",
            CStr::from_bytes_with_nul(name).unwrap().to_string_lossy()
        )));
    }
    Ok(std::mem::transmute_copy(&address))
}

impl NativeApi {
    fn open(path: &str) -> Result<Arc<Self>, BackendError> {
        let wide = path.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err(BackendError::new(format!(
                "failed to load CRAI llama bridge: {path}"
            )));
        }
        let loaded = unsafe {
            (|| {
                let version: VersionFn = symbol(module, b"crai_llama_bridge_version\0")?;
                let version_ptr = version();
                if version_ptr.is_null()
                    || CStr::from_ptr(version_ptr).to_bytes() != b"crai-llama-bridge/1"
                {
                    return Err(BackendError::new(
                        "unsupported CRAI llama bridge ABI version",
                    ));
                }
                Ok(Self {
                    module,
                    model_load: symbol(module, b"crai_llama_model_load\0")?,
                    model_free: symbol(module, b"crai_llama_model_free\0")?,
                    context_create: symbol(module, b"crai_llama_context_create\0")?,
                    context_free: symbol(module, b"crai_llama_context_free\0")?,
                    generate: symbol(module, b"crai_llama_generate\0")?,
                })
            })()
        };
        match loaded {
            Ok(api) => Ok(Arc::new(api)),
            Err(error) => {
                unsafe {
                    let _ = FreeLibrary(module);
                }
                Err(error)
            }
        }
    }
}

struct LoadedModel {
    model: *mut c_void,
    context: *mut c_void,
}
unsafe impl Send for LoadedModel {}
impl Drop for LoadedModel {
    fn drop(&mut self) {
        // Context must be destroyed before its owning model.
        // The API Arc is retained by NativeLlamaCppAdapter for the full lifetime.
    }
}

struct GenerationCallbackContext<'a> {
    sink: &'a mut dyn TokenSink,
    cancellation: &'a CancellationFlag,
    error: Option<BackendError>,
}
unsafe extern "C" fn on_native_token(data: *const c_char, len: u32, user_data: *mut c_void) -> i32 {
    let context = &mut *user_data.cast::<GenerationCallbackContext<'_>>();
    if data.is_null() {
        return -1;
    }
    let bytes = std::slice::from_raw_parts(data.cast::<u8>(), len as usize);
    match std::str::from_utf8(bytes) {
        Ok(token) => match context.sink.push(GenerationEvent::Token(token.to_owned())) {
            Ok(()) => 0,
            Err(error) => {
                context.error = Some(error);
                -1
            }
        },
        Err(error) => {
            context.error = Some(BackendError::new(format!(
                "native token was not UTF-8: {error}"
            )));
            -1
        }
    }
}
unsafe extern "C" fn native_cancelled(user_data: *mut c_void) -> i32 {
    let context = &*user_data.cast::<GenerationCallbackContext<'_>>();
    i32::from(context.cancellation.is_cancelled())
}

pub struct NativeLlamaCppAdapter {
    api: Arc<NativeApi>,
    models: Mutex<HashMap<String, LoadedModel>>,
    gpu_layers: i32,
    threads: i32,
    output_capacity: usize,
}
unsafe impl Send for NativeLlamaCppAdapter {}
unsafe impl Sync for NativeLlamaCppAdapter {}

impl NativeLlamaCppAdapter {
    pub fn new(
        bridge_dll: impl AsRef<str>,
        gpu_layers: i32,
        threads: i32,
    ) -> Result<Self, BackendError> {
        if threads <= 0 {
            return Err(BackendError::new(
                "native llama.cpp thread count must be positive",
            ));
        }
        Ok(Self {
            api: NativeApi::open(bridge_dll.as_ref())?,
            models: Mutex::new(HashMap::new()),
            gpu_layers,
            threads,
            output_capacity: 16 * 1024 * 1024,
        })
    }

    fn generate_inner(
        &self,
        model_id: &str,
        request: GenerationRequest,
        cancellation: CancellationFlag,
        sink: &mut dyn TokenSink,
    ) -> Result<ExecutionStats, BackendError> {
        request.validate()?;
        if cancellation.is_cancelled() {
            return Err(BackendError::new(
                "generation cancelled before native execution",
            ));
        }
        let prompt = if request.messages.is_empty() {
            request.prompt.clone()
        } else {
            request
                .messages
                .iter()
                .map(|m| format!("{}: {}", m.role, m.content))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let prompt = CString::new(prompt)
            .map_err(|_| BackendError::new("native prompt contains an interior NUL byte"))?;
        let mut models = self
            .models
            .lock()
            .map_err(|_| BackendError::new("native model registry lock poisoned"))?;
        let loaded = models
            .get_mut(model_id)
            .ok_or_else(|| BackendError::new(format!("native model is not loaded: {model_id}")))?;
        let mut output = vec![0_i8; self.output_capacity];
        let (mut bytes, mut prompt_tokens, mut generated_tokens) = (0_u32, 0_u32, 0_u32);
        let started = Instant::now();
        let mut callback_context = GenerationCallbackContext {
            sink,
            cancellation: &cancellation,
            error: None,
        };
        let status = unsafe {
            (self.api.generate)(
                loaded.context,
                prompt.as_ptr(),
                request.max_new_tokens,
                output.as_mut_ptr(),
                output.len() as u32,
                &mut bytes,
                &mut prompt_tokens,
                &mut generated_tokens,
                Some(on_native_token),
                Some(native_cancelled),
                (&mut callback_context as *mut GenerationCallbackContext<'_>).cast(),
            )
        };
        if let Some(error) = callback_context.error {
            return Err(error);
        }
        let elapsed = started.elapsed();
        if status == 1 && cancellation.is_cancelled() {
            return Err(BackendError::new("native generation cancelled"));
        }
        if status != 0 {
            return Err(BackendError::new(format!(
                "native llama generation failed with bridge status {status}"
            )));
        }
        if cancellation.is_cancelled() {
            return Err(BackendError::new(
                "generation cancellation arrived after native decode completed",
            ));
        }
        callback_context.sink.push(GenerationEvent::Finished)?;
        Ok(ExecutionStats {
            prompt_tokens: u64::from(prompt_tokens),
            generated_tokens: u64::from(generated_tokens),
            time_to_first_token: None,
            prefill_duration: elapsed,
            decode_duration: std::time::Duration::ZERO,
            total_duration: elapsed,
        })
    }
}

impl Drop for NativeLlamaCppAdapter {
    fn drop(&mut self) {
        if let Ok(models) = self.models.get_mut() {
            for (_, mut loaded) in models.drain() {
                unsafe {
                    (self.api.context_free)(loaded.context);
                    (self.api.model_free)(loaded.model);
                }
                loaded.context = ptr::null_mut();
                loaded.model = ptr::null_mut();
            }
        }
    }
}

impl InferenceBackend for NativeLlamaCppAdapter {
    fn kind(&self) -> BackendKind {
        BackendKind::Native
    }
    fn capabilities(&self) -> BackendCapabilities {
        // Token callbacks are synchronous and cancellation is polled between decode steps.
        BackendCapabilities {
            streaming: true,
            cancellation: true,
            gpu_offload: self.gpu_layers != 0,
            ..Default::default()
        }
    }
    fn load<'a>(&'a self, model: &'a ModelSpec) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            model.validate()?;
            let path = CString::new(model.model_path.as_str())
                .map_err(|_| BackendError::new("model path contains an interior NUL byte"))?;
            let native_model = unsafe { (self.api.model_load)(path.as_ptr(), self.gpu_layers) };
            if native_model.is_null() {
                return Err(BackendError::new("llama.cpp failed to load native model"));
            }
            let context = unsafe {
                (self.api.context_create)(native_model, model.context_tokens, self.threads)
            };
            if context.is_null() {
                unsafe {
                    (self.api.model_free)(native_model);
                }
                return Err(BackendError::new(
                    "llama.cpp failed to create native context",
                ));
            }
            let mut models = self
                .models
                .lock()
                .map_err(|_| BackendError::new("native model registry lock poisoned"))?;
            if models.contains_key(&model.model_id) {
                unsafe {
                    (self.api.context_free)(context);
                    (self.api.model_free)(native_model);
                }
                return Err(BackendError::new(format!(
                    "native model is already loaded: {}",
                    model.model_id
                )));
            }
            models.insert(
                model.model_id.clone(),
                LoadedModel {
                    model: native_model,
                    context,
                },
            );
            Ok(())
        })
    }
    fn unload<'a>(&'a self, model_id: &'a str) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            let mut models = self
                .models
                .lock()
                .map_err(|_| BackendError::new("native model registry lock poisoned"))?;
            if let Some(mut loaded) = models.remove(model_id) {
                unsafe {
                    (self.api.context_free)(loaded.context);
                    (self.api.model_free)(loaded.model);
                }
                loaded.context = ptr::null_mut();
                loaded.model = ptr::null_mut();
            }
            Ok(())
        })
    }
    fn generate<'a>(
        &'a self,
        request: GenerationRequest,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        Box::pin(async move {
            let model_id = self
                .models
                .lock()
                .map_err(|_| BackendError::new("native model registry lock poisoned"))?
                .keys()
                .next()
                .cloned()
                .ok_or_else(|| BackendError::new("no native model is loaded"))?;
            self.generate_inner(&model_id, request, cancellation, sink)
        })
    }
    fn generate_for_model<'a>(
        &'a self,
        model_id: &'a str,
        request: GenerationRequest,
        cancellation: CancellationFlag,
        sink: &'a mut dyn TokenSink,
    ) -> BackendFuture<'a, ExecutionStats> {
        Box::pin(async move { self.generate_inner(model_id, request, cancellation, sink) })
    }
}
