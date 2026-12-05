//! Runs mods on the browser's WebAssembly engine.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use js_sys::{Function, Object, Reflect, Uint8Array, WebAssembly};
use rve_protocol::modabi::IMPORT_MODULE;
use rve_sim::{HostSlot, ModError, ModHostApi, ModInstance, ModRuntime};
use wasm_bindgen::prelude::*;

/// Instantiates each mod as its own WebAssembly instance, with its own
/// memory, sharing nothing with the engine but the three imports.
///
/// The browser cannot interrupt a handler that never returns, so unlike the
/// native runtime this one cannot stop an infinite loop.
pub struct WebRuntime;

fn js_error(value: JsValue) -> ModError {
    let text = value
        .dyn_ref::<js_sys::Error>()
        .map(|error| String::from(error.message()))
        .or_else(|| value.as_string())
        .unwrap_or_else(|| "unknown error".into());
    ModError(text)
}

/// State shared between a mod's import closures and its instance.
#[derive(Default)]
struct Shared {
    host: HostSlot,
    memory: RefCell<Option<WebAssembly::Memory>>,
    /// Reply of the last `call`, waiting to be collected with `reply`.
    reply: RefCell<Vec<u8>>,
    /// Set when an import was handed a pointer outside the mod's memory.
    fault: Cell<bool>,
}

impl Shared {
    /// A fresh view of the mod's memory. It must not be kept: growing the
    /// memory detaches earlier views.
    fn view(&self) -> Option<Uint8Array> {
        self.memory.borrow().as_ref().map(|memory| Uint8Array::new(&memory.buffer()))
    }

    fn read(&self, ptr: u32, len: u32) -> Option<Vec<u8>> {
        let view = self.view()?;
        match ptr.checked_add(len) {
            Some(end) if end <= view.length() => Some(view.subarray(ptr, end).to_vec()),
            _ => {
                self.fault.set(true);
                None
            }
        }
    }

    fn write(&self, ptr: u32, bytes: &[u8]) {
        let fits = self.view().filter(|view| ptr as u64 + bytes.len() as u64 <= u64::from(view.length()));
        match fits {
            Some(view) => view.set(&Uint8Array::from(bytes), ptr),
            None => self.fault.set(true),
        }
    }
}

impl ModRuntime for WebRuntime {
    fn instantiate(&mut self, wasm: &[u8]) -> Result<Box<dyn ModInstance>, ModError> {
        let module = WebAssembly::Module::new(&Uint8Array::from(wasm).into()).map_err(js_error)?;
        let shared = Rc::new(Shared::default());

        let send = {
            let shared = shared.clone();
            Closure::<dyn Fn(u32, u32)>::new(move |ptr, len| {
                if let Some(bytes) = shared.read(ptr, len) {
                    shared.host.with(|host| host.send(&bytes));
                }
            })
        };
        let call = {
            let shared = shared.clone();
            Closure::<dyn Fn(u32, u32) -> u32>::new(move |ptr, len| {
                let reply = shared
                    .read(ptr, len)
                    .and_then(|bytes| shared.host.with(|host| host.call(&bytes)))
                    .unwrap_or_default();
                let len = reply.len() as u32;
                *shared.reply.borrow_mut() = reply;
                len
            })
        };
        let reply = {
            let shared = shared.clone();
            Closure::<dyn Fn(u32)>::new(move |out| {
                let reply = std::mem::take(&mut *shared.reply.borrow_mut());
                shared.write(out, &reply);
            })
        };

        let functions = Object::new();
        let imports = Object::new();
        for (name, function) in [("send", send.as_ref()), ("call", call.as_ref()), ("reply", reply.as_ref())] {
            Reflect::set(&functions, &name.into(), function).map_err(js_error)?;
        }
        Reflect::set(&imports, &IMPORT_MODULE.into(), &functions).map_err(js_error)?;

        let instance = WebAssembly::Instance::new(&module, &imports).map_err(js_error)?;
        let exports = instance.exports();
        let export = |name: &str| Reflect::get(&exports, &name.into()).ok().filter(|v| !v.is_undefined());
        let missing = |name: &str| ModError(format!("the mod does not export `{name}`"));
        let memory: WebAssembly::Memory =
            export("memory").and_then(|v| v.dyn_into().ok()).ok_or_else(|| missing("memory"))?;
        let alloc: Function =
            export("rve_alloc").and_then(|v| v.dyn_into().ok()).ok_or_else(|| missing("rve_alloc"))?;
        let receive: Function =
            export("rve_receive").and_then(|v| v.dyn_into().ok()).ok_or_else(|| missing("rve_receive"))?;
        *shared.memory.borrow_mut() = Some(memory);

        Ok(Box::new(WebMod { shared, alloc, receive, _imports: (send, call, reply) }))
    }
}

struct WebMod {
    shared: Rc<Shared>,
    alloc: Function,
    receive: Function,
    /// The import closures must live as long as the instance that calls them.
    _imports: (Closure<dyn Fn(u32, u32)>, Closure<dyn Fn(u32, u32) -> u32>, Closure<dyn Fn(u32)>),
}

impl ModInstance for WebMod {
    fn deliver(&mut self, event: &[u8], host: &mut dyn ModHostApi) -> Result<(), ModError> {
        let shared = &self.shared;
        shared.host.enter(host, || {
            let len = event.len() as u32;
            // A trap inside the mod surfaces here as a JavaScript exception.
            let ptr = self.alloc.call1(&JsValue::NULL, &len.into()).map_err(js_error)?;
            let ptr = ptr.as_f64().ok_or_else(|| ModError("`rve_alloc` did not return a pointer".into()))? as u32;
            shared.write(ptr, event);
            if !shared.fault.get() {
                self.receive.call2(&JsValue::NULL, &ptr.into(), &len.into()).map_err(js_error)?;
            }
            if shared.fault.get() {
                return Err(ModError("passed a pointer outside its memory".into()));
            }
            Ok(())
        })
    }
}
