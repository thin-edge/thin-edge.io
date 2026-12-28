use crate::js_lib;
use crate::js_lib::kv_store::FlowContextHandle;
use crate::js_script::JsScript;
use crate::js_value::JsonValue;
use crate::LoadError;
use camino::Utf8Path;
use rquickjs::module::Evaluated;
use rquickjs::Ctx;
use rquickjs::Error;
use rquickjs::FromJs;
use rquickjs::Module;
use rquickjs::Promise;
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tracing::debug;
use tracing::Instrument;

pub struct JsRuntime {
    runtime: rquickjs::AsyncRuntime,
    store: FlowContextHandle,
    worker: mpsc::Sender<JsRequest>,
    module_sources: HashMap<String, Vec<u8>>,
    config: JsRuntimeConfig,
}

#[derive(Clone)]
pub struct JsRuntimeConfig {
    pub heap_size: usize,
    pub stack_size: usize,
    pub execution_timeout: Duration,
}

impl Default for JsRuntimeConfig {
    fn default() -> Self {
        JsRuntimeConfig {
            heap_size: 16 * 1024 * 1024,
            stack_size: 256 * 1024,
            execution_timeout: Duration::from_secs(5),
        }
    }
}

static TIME_CREDITS: AtomicUsize = AtomicUsize::new(1000);

impl JsRuntime {
    pub async fn with_default() -> Result<Self, LoadError> {
        Self::try_new(JsRuntimeConfig::default(), FlowContextHandle::default()).await
    }

    pub async fn with_config(config: JsRuntimeConfig) -> Result<Self, LoadError> {
        Self::try_new(config, FlowContextHandle::default()).await
    }

    pub async fn try_new(
        config: JsRuntimeConfig,
        store: FlowContextHandle,
    ) -> Result<Self, LoadError> {
        let runtime = Self::new_runtime(&config).await?;
        let context = rquickjs::AsyncContext::full(&runtime).await?;
        let worker = JsWorker::spawn(context, store.clone()).await;
        let module_sources = HashMap::new();
        Ok(JsRuntime {
            runtime,
            store,
            worker,
            module_sources,
            config,
        })
    }

    async fn new_runtime(config: &JsRuntimeConfig) -> Result<rquickjs::AsyncRuntime, LoadError> {
        let runtime = rquickjs::AsyncRuntime::new()?;
        runtime.set_memory_limit(config.heap_size).await;
        runtime.set_max_stack_size(config.stack_size).await;
        runtime
            .set_interrupt_handler(Some(Box::new(|| {
                let credits = TIME_CREDITS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                credits == 0
            })))
            .await;
        Ok(runtime)
    }

    pub fn context_handle(&self) -> FlowContextHandle {
        self.store.clone()
    }

    pub async fn load_script(&mut self, script: &mut JsScript) -> Result<(), LoadError> {
        let exports = self
            .load_file(script.module_name.to_owned(), script.path())
            .await?;
        Self::set_exports(script, &exports);
        Ok(())
    }

    pub async fn load_script_literal(
        &mut self,
        script: &mut JsScript,
        source: impl Into<Vec<u8>>,
    ) -> Result<(), LoadError> {
        let exports = self.load_js(script.module_name.to_owned(), source).await?;
        Self::set_exports(script, &exports);
        Ok(())
    }

    fn set_exports(script: &mut JsScript, exports: &[&str]) {
        for export in exports {
            match *export {
                "onMessage" => script.is_defined = true,
                "onInterval" => script.is_periodic = true,
                "onStartup" => script.has_startup = true,
                _ => (),
            }
        }
        if !script.is_defined {
            tracing::warn!(target: "flows", "Flow script with no 'onMessage' function: {}", script.path);
        }
    }

    async fn load_file(
        &mut self,
        module_name: String,
        path: impl AsRef<Utf8Path>,
    ) -> Result<Vec<&'static str>, LoadError> {
        let path = path.as_ref();
        let source = tokio::fs::read_to_string(path)
            .await
            .map_err(|err| LoadError::from_io(err, path))?;
        self.load_js(module_name, source).await
    }

    async fn load_js(
        &mut self,
        name: String,
        source: impl Into<Vec<u8>>,
    ) -> Result<Vec<&'static str>, LoadError> {
        if self.module_sources.remove(&name).is_some() {
            // As rquickjs fails to drop old module versions,
            // a new worker has to be created with fresh new Async Runtime & Context
            self.runtime = Self::new_runtime(&self.config).await?;
            let context = rquickjs::AsyncContext::full(&self.runtime).await?;
            self.worker = JsWorker::spawn(context, self.store.clone()).await;
            for (n, s) in &self.module_sources {
                self.load_new_js(n.to_owned(), s.clone()).await?;
            }
        }

        let source = source.into();
        let exports = self.load_new_js(name.clone(), source.clone()).await?;
        self.module_sources.insert(name, source);
        Ok(exports)
    }

    async fn load_new_js(
        &self,
        name: String,
        source: impl Into<Vec<u8>>,
    ) -> Result<Vec<&'static str>, LoadError> {
        let (sender, receiver) = oneshot::channel();
        let source = source.into();
        let imports = vec!["onMessage", "onInterval", "onStartup"];
        TIME_CREDITS.store(100000, std::sync::atomic::Ordering::Relaxed);
        self.send(
            receiver,
            JsRequest::LoadModule {
                name,
                source,
                imports,
                sender,
            },
        )
        .await?
    }

    pub async fn call_function(
        &self,
        module: &str,
        function: &str,
        args: Vec<JsonValue>,
    ) -> Result<JsonValue, LoadError> {
        let (sender, receiver) = oneshot::channel();
        TIME_CREDITS.store(1000, std::sync::atomic::Ordering::Relaxed);
        self.send(
            receiver,
            JsRequest::CallFunction {
                module: module.to_string(),
                function: function.to_string(),
                args,
                sender,
            },
        )
        .await?
    }

    pub async fn dump_memory_stats(&self) -> serde_json::Value {
        let usage = self.runtime.memory_usage().await;
        serde_json::json!({
            "malloc_bytes": usage.malloc_size,
            "memory_used_bytes": usage.memory_used_size,
            "function_count": usage.js_func_count,
            "object_count": usage.obj_count,
        })
    }

    async fn send<Response>(
        &self,
        mut receiver: oneshot::Receiver<Response>,
        request: JsRequest,
    ) -> Result<Response, LoadError> {
        if self.worker.send(request).await.is_err() {
            panic!("No JS runtime");
        }

        // FIXME: The following timeout is not working
        //  - see unit test: js_script::while_loop
        //  - the issue is that the quickjs runtime fails to yield when executing `while(true)`
        //  - Using task::spawn_blocking to launch the quickjs runtime doesn't help
        //    - A timeout is the properly raised
        //    - but the JS runtime keeps executing `while(true)` and is no more responsive.
        match tokio::time::timeout(self.config.execution_timeout, &mut receiver).await {
            Ok(Err(_)) => panic!("JS runtime crashed"),
            Ok(Ok(response)) => Ok(response),
            Err(_) => Err(LoadError::Timeout),
        }
    }
}

enum JsRequest {
    LoadModule {
        name: String,
        source: Vec<u8>,
        imports: Vec<&'static str>,
        sender: oneshot::Sender<Result<Vec<&'static str>, LoadError>>,
    },
    CallFunction {
        module: String,
        function: String,
        args: Vec<JsonValue>,
        sender: oneshot::Sender<Result<JsonValue, LoadError>>,
    },
}

struct JsWorker {
    context: rquickjs::AsyncContext,
    requests: mpsc::Receiver<JsRequest>,
}

impl JsWorker {
    pub async fn spawn(
        context: rquickjs::AsyncContext,
        store: FlowContextHandle,
    ) -> mpsc::Sender<JsRequest> {
        let (sender, requests) = mpsc::channel(100);
        tokio::spawn(
            async move {
                let worker = JsWorker { context, requests };
                worker.run(store).await
            }
            .instrument(tracing::Span::current()),
        );
        sender
    }

    async fn run(mut self, store: FlowContextHandle) {
        let result = self
            .context
            .async_with(async |ctx| {
                js_lib::console::init(&ctx);
                js_lib::crypto::init(&ctx);
                js_lib::text_decoder::init(&ctx);
                js_lib::text_encoder::init(&ctx);
                store.init(&ctx);
                let mut modules = JsModules::new();
                loop {
                    let request = match self.requests.try_recv() {
                        Ok(request) => request,
                        Err(_) => {
                            // A job that fails outside this closure cancels it, which would stop the worker.
                            // So no job is left in the queue when the worker waits for the next request.
                            drain_jobs(&ctx);
                            match self.requests.recv().await {
                                Some(request) => request,
                                None => break,
                            }
                        }
                    };
                    match request {
                        JsRequest::LoadModule {
                            name,
                            source,
                            sender,
                            imports,
                        } => {
                            let result = modules
                                .load_module(ctx.clone(), name, source, imports)
                                .await;
                            let _ = sender.send(result);
                        }
                        JsRequest::CallFunction {
                            module,
                            function,
                            args,
                            sender,
                        } => {
                            let result = modules
                                .call_function(ctx.clone(), module, function, args)
                                .await;
                            let _ = sender.send(result);
                        }
                    }
                }
            })
            .await;

        if let Err(err) = result {
            tracing::error!(target: "flows", "The JS runtime stopped unexpectedly: {err}");
        }
    }
}

struct JsModules<'js> {
    modules: HashMap<String, Module<'js, Evaluated>>,
}

impl<'js> JsModules<'js> {
    fn new() -> Self {
        JsModules {
            modules: HashMap::new(),
        }
    }

    async fn load_module(
        &mut self,
        ctx: Ctx<'js>,
        name: String,
        source: Vec<u8>,
        imports: Vec<&'static str>,
    ) -> Result<Vec<&'static str>, LoadError> {
        debug!(target: "flows", "compile({name})");
        assert!(
            !self.modules.contains_key(&name),
            "reloading a module leaks memory"
        );
        let module = Module::declare(ctx.clone(), name.clone(), source)
            .map_err(|err| LoadError::from_js(&ctx, err))?;
        let (module, p) = module.eval().map_err(|err| LoadError::from_js(&ctx, err))?;
        let () = finish_promise(&p).map_err(|err| LoadError::from_js(&ctx, err))?;

        let mut exports = vec![];
        for import in imports {
            if let Ok(Some(v)) = module.get(import) {
                if rquickjs::Function::from_value(v).is_ok() {
                    exports.push(import);
                }
            }
        }

        self.modules.insert(name, module);
        Ok(exports)
    }

    async fn call_function(
        &mut self,
        ctx: Ctx<'js>,
        module_name: String,
        function: String,
        args: Vec<JsonValue>,
    ) -> Result<JsonValue, LoadError> {
        debug!(target: "flows", "link({module_name}.{function})");
        let module = self
            .modules
            .get(&module_name)
            .ok_or_else(|| LoadError::UnknownModule {
                module_name: module_name.clone(),
            })?;
        let f: rquickjs::Value = module
            .get(&function)
            .map_err(|_| LoadError::UnknownFunction {
                module_name: module_name.clone(),
                function: function.clone(),
            })?;
        let f = rquickjs::Function::from_value(f).map_err(|_| LoadError::UnknownFunction {
            module_name: module_name.clone(),
            function: function.clone(),
        })?;

        let r = match &args[..] {
            [] => f.call(()),
            [v0] => f.call((v0,)),
            [v0, v1] => f.call((v0, v1)),
            [v0, v1, v2] => f.call((v0, v1, v2)),
            [v0, v1, v2, v3] => f.call((v0, v1, v2, v3)),
            [v0, v1, v2, v3, v4] => f.call((v0, v1, v2, v3, v4)),
            [v0, v1, v2, v3, v4, v5] => f.call((v0, v1, v2, v3, v4, v5)),
            _ => unreachable!("tedge flows API doesn't have functions with >6 arguments"),
        };

        debug!(target: "flows", "execute({module_name}.{function}) => {r:?}");
        r.map_err(|err| LoadError::from_js(&ctx, err))
    }
}

/// Runs all the pending JS jobs, such as promise reactions and `queueMicrotask` callbacks
///
/// A job that throws is logged and doesn't prevent the remaining jobs from running.
fn drain_jobs(ctx: &Ctx<'_>) {
    while let Err(failure) = ctx.drain_jobs() {
        let err = match failure.into_value(ctx) {
            Ok(exception) => ctx.throw(exception),
            Err(err) => err,
        };
        log_job_failure(&LoadError::from_js(ctx, err));
    }
}

/// Runs the pending JS jobs until the promise is settled and returns its outcome
///
/// Contrary to [`Promise::finish`], an exception thrown by a job is only reported
/// if the promise is never settled, as this job might be the one that had to settle it.
pub(crate) fn finish_promise<'js, T: FromJs<'js>>(promise: &Promise<'js>) -> rquickjs::Result<T> {
    let ctx = promise.ctx();
    let mut last_exception = None;
    loop {
        match promise.finish() {
            Err(Error::Exception) => {
                // Either the promise has been rejected or a job failed
                let exception = ctx.catch();
                if let Some(outcome) = promise.result() {
                    return outcome;
                }
                let err = ctx.throw(exception.clone());
                log_job_failure(&LoadError::from_js(ctx, err));
                last_exception = Some(exception);
            }
            Err(Error::WouldBlock) => {
                return Err(match last_exception {
                    Some(exception) => ctx.throw(exception),
                    None => Error::WouldBlock,
                });
            }
            outcome => return outcome,
        }
    }
}

fn log_job_failure(err: &LoadError) {
    tracing::warn!(target: "flows", "Uncaught exception in a JS job: {err}");
}

impl LoadError {
    fn from_js(ctx: &Ctx<'_>, err: Error) -> Self {
        let caught = ctx.catch();
        if let Some(ex) = caught.as_exception() {
            LoadError::JsException {
                message: ex.message().unwrap_or_default(),
                stack: ex.stack().unwrap_or_default(),
            }
        } else if let Some(s) = caught.as_string() {
            // OOM: QuickJS couldn't allocate the Exception object and fell back to
            // storing "out of memory" as a string atom.
            LoadError::JsException {
                message: s.to_string().unwrap_or_default(),
                stack: String::new(),
            }
        } else if caught.is_null() && matches!(err, Error::Exception) {
            // Severe OOM: QuickJS couldn't allocate any exception value at all.
            LoadError::JsException {
                message: "out of memory".to_owned(),
                stack: String::new(),
            }
        } else {
            err.into()
        }
    }
}
