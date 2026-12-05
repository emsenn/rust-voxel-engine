// Where a world is kept between visits: an IndexedDB database with one
// table of records, `key -> bytes`. This is the browser's implementation
// of the store the simulation talks to (see `rve-sim/src/store.rs`); the
// simulation decides what the records are.

const TABLE = 'records';

function done(request) {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

function open(name) {
  const request = indexedDB.open(name, 1);
  request.onupgradeneeded = () => request.result.createObjectStore(TABLE);
  return done(request);
}

// Opens the world called `name`, forgetting what was saved first if
// `fresh` is set.
export async function openStore(name, fresh = false) {
  if (fresh) await done(indexedDB.deleteDatabase(name));
  const db = await open(name);
  // If another tab deletes or upgrades the database, let go of it.
  db.onversionchange = () => db.close();

  return {
    // Every key, as an array of strings.
    keys() {
      return done(db.transaction(TABLE).objectStore(TABLE).getAllKeys());
    },

    // The bytes of one record, or undefined.
    get(key) {
      return done(db.transaction(TABLE).objectStore(TABLE).get(key));
    },

    // Replaces the records whose value is a Uint8Array and removes those
    // whose value is null, in one transaction: all of it or none.
    write(keys, values) {
      return new Promise((resolve, reject) => {
        const transaction = db.transaction(TABLE, 'readwrite');
        const table = transaction.objectStore(TABLE);
        keys.forEach((key, index) => {
          if (values[index] === null) table.delete(key);
          else table.put(values[index], key);
        });
        transaction.oncomplete = () => resolve();
        transaction.onerror = () => reject(transaction.error);
        transaction.onabort = () => reject(transaction.error ?? new Error('the write was aborted'));
      });
    },
  };
}
