//! The world's store in a browser: IndexedDB, reached through the small
//! JavaScript object `web/store.js` makes.

use js_sys::{Array, Promise, Uint8Array};
use rve_actor::Addr;
use rve_sim::store::{StoreMsg, StoreReply};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen]
extern "C" {
    /// What `openStore` in `web/store.js` returns.
    pub type JsStore;

    /// Resolves to an array of strings.
    #[wasm_bindgen(method)]
    fn keys(this: &JsStore) -> Promise;

    /// Resolves to a `Uint8Array`, or `undefined`.
    #[wasm_bindgen(method)]
    fn get(this: &JsStore, key: &str) -> Promise;

    /// `values[i]` is a `Uint8Array` to store under `keys[i]`, or `null`
    /// to remove it.
    #[wasm_bindgen(method)]
    fn write(this: &JsStore, keys: &Array, values: &Array) -> Promise;
}

/// An address that carries out what the simulation asks of the store and
/// sends the answers to `reply`.
pub fn address(store: JsStore, reply: Addr<StoreReply>) -> Addr<StoreMsg> {
    Addr::from_fn(move |msg: StoreMsg| match msg {
        StoreMsg::List => {
            let answer = reply.clone();
            settle(&store.keys(), reply.clone(), move |keys| {
                let keys = Array::from(&keys).iter().filter_map(|key| key.as_string()).collect();
                answer.send(StoreReply::Keys(keys));
            });
        }
        StoreMsg::Load { key } => {
            let answer = reply.clone();
            let promise = store.get(&key);
            settle(&promise, reply.clone(), move |value| {
                let value = (!value.is_undefined()).then(|| Uint8Array::new(&value).to_vec());
                answer.send(StoreReply::Loaded { key, value });
            });
        }
        StoreMsg::Write { records } => {
            let keys = Array::new();
            let values = Array::new();
            for (key, value) in records {
                keys.push(&key.into());
                values.push(&value.map_or(JsValue::NULL, |bytes| Uint8Array::from(bytes.as_slice()).into()));
            }
            settle(&store.write(&keys, &values), reply.clone(), |_| {});
        }
    })
}

/// Runs `then` with what the promise resolves to, or reports why it failed.
fn settle(promise: &Promise, reply: Addr<StoreReply>, then: impl FnOnce(JsValue) + 'static) {
    let future = JsFuture::from(promise.clone());
    wasm_bindgen_futures::spawn_local(async move {
        match future.await {
            Ok(value) => then(value),
            Err(error) => {
                let reason = error
                    .dyn_ref::<js_sys::Error>()
                    .map_or_else(|| format!("{error:?}"), |error| String::from(error.message()));
                reply.send(StoreReply::Failed { reason });
            }
        }
    });
}
