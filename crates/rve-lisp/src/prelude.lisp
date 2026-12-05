; The part of the core library that is written in the language itself.
;
; Everything that takes a function argument lives here, not in native code,
; so that it is metered and can be paused like any other program.

; Documentation strings, by function name: [parameters text].
(def *docs* {})

; (defn name [params] body...)
; (defn name "what it does" [params] body...)
(defmacro defn [name & more]
  (if (string? (first more))
    `(do (put! *docs* '~name ['~(first (rest more)) ~(first more)])
         (def ~name (fn ~name ~@(rest more))))
    `(def ~name (fn ~name ~@more))))

(defmacro when [test & body]
  `(if ~test (do ~@body) nil))

(defmacro unless [test & body]
  `(if ~test nil (do ~@body)))

; (cond test value, test value, ...)   use `true` for the fallback
(defmacro cond [& clauses]
  (if (empty? clauses)
    nil
    `(if ~(first clauses)
       ~(first (rest clauses))
       (cond ~@(rest (rest clauses))))))

; (case x  1 "one"  [2 3] "few"  "many")   a vector matches any element
(defmacro case [value & clauses]
  (let [v (gensym)
        expand (fn expand [cs]
                 (cond
                   (empty? cs) nil
                   (empty? (rest cs)) (first cs)
                   true (let [k (first cs)
                              test (if (vector? k)
                                     `(or ~@(map (fn [x] `(= ~v '~x)) k))
                                     `(= ~v '~k))]
                          `(if ~test ~(first (rest cs)) ~(expand (rest (rest cs)))))))]
    `(let [~v ~value] ~(expand clauses))))

; (-> x (f a) g)  is  (g (f x a))
(defmacro -> [x & forms]
  (reduce (fn [acc form]
            (if (list? form)
              `(~(first form) ~acc ~@(rest form))
              `(~form ~acc)))
          x forms))

; (->> x (f a) g)  is  (g (f a x))
(defmacro ->> [x & forms]
  (reduce (fn [acc form]
            (if (list? form)
              `(~@form ~acc)
              `(~form ~acc)))
          x forms))

(defmacro when-let [binding & body]
  `(let [~(nth binding 0) ~(nth binding 1)]
     (when ~(nth binding 0) ~@body)))

(defmacro if-let [binding then else]
  `(let [~(nth binding 0) ~(nth binding 1)]
     (if ~(nth binding 0) ~then ~else)))

; (dotimes [i 10] ...)
(defmacro dotimes [binding & body]
  (let [i (nth binding 0) n (gensym)]
    `(let [~n ~(nth binding 1) ~i 0]
       (while (< ~i ~n)
         ~@body
         (set! ~i (+ ~i 1))))))

; (doseq [x coll] ...)
(defmacro doseq [binding & body]
  `(each (fn [~(nth binding 0)] ~@body) ~(nth binding 1)))

; (for [x coll] expr)  collects the values of expr into a vector
(defmacro for [binding & body]
  `(vec (map (fn [~(nth binding 0)] ~@body) ~(nth binding 1))))

(def inc (fn inc [n] (+ n 1)))
(def dec (fn dec [n] (- n 1)))

(defn identity
  "Returns its argument."
  [x] x)
(defn zero? [n] (= n 0))
(defn pos? [n] (> n 0))
(defn neg? [n] (< n 0))
(defn even? [n] (= (rem n 2) 0))
(defn odd? [n] (not (even? n)))
(defn second
  "The second element, or nil."
  [coll] (nth coll 1 nil))

(defn last
  "The last element, or nil."
  [coll]
  (let [v (vec coll) n (count v)]
    (if (> n 0) (nth v (- n 1)) nil)))

(defn each
  "Calls f on every element, for its effects. For a table, calls (f key value)."
  [f coll]
  (if (table? coll)
    (each (fn [k] (f k (get coll k))) (keys coll))
    (let [v (vec coll) n (count v) i 0]
      (while (< i n)
        (f (nth v i))
        (set! i (+ i 1))))))

(defn map
  "The results of calling f on every element: a vector for a vector, a list for a list."
  [f coll]
  (let [v (vec coll) n (count v) i 0 out []]
    (while (< i n)
      (push! out (f (nth v i)))
      (set! i (+ i 1)))
    (if (vector? coll) out (seq out))))

(defn filter
  "The elements for which (f x) is true."
  [f coll]
  (let [v (vec coll) n (count v) i 0 out []]
    (while (< i n)
      (when (f (nth v i)) (push! out (nth v i)))
      (set! i (+ i 1)))
    (if (vector? coll) out (seq out))))

(defn reduce
  "Combines the elements: (f (f (f init a) b) c) ..."
  [f init coll]
  (let [v (vec coll) n (count v) i 0 acc init]
    (while (< i n)
      (set! acc (f acc (nth v i)))
      (set! i (+ i 1)))
    acc))

(defn some
  "The first true (f x), or nil."
  [f coll]
  (let [v (vec coll) n (count v) i 0 found nil]
    (while (and (< i n) (not found))
      (set! found (f (nth v i)))
      (set! i (+ i 1)))
    found))

(defn every?
  "Whether (f x) is true for every element."
  [f coll]
  (not (some (fn [x] (not (f x))) coll)))

(defn find
  "The first element for which (f x) is true, or nil."
  [f coll]
  (some (fn [x] (if (f x) x nil)) coll))

(defn sort-by
  "Sorts by the value of (f x)."
  [f coll]
  (let [sorted (sort-pairs (map (fn [x] [(f x) x]) (vec coll)))]
    (if (vector? coll) sorted (seq sorted))))

(defn partial
  "A function that calls f with these arguments in front of its own."
  [f & head]
  (fn [& tail] (apply f (concat head tail))))

(defn comp
  "A function that applies g, then f to the result."
  [f g]
  (fn [& args] (f (apply g args))))

(defn update!
  "Replaces the value at key by (f value)."
  [coll key f]
  (put! coll key (f (get coll key))))

(defn take
  "The first n elements."
  [n coll] (slice coll 0 n))
(defn drop
  "Everything after the first n elements."
  [n coll] (slice coll n))

(defn load-string
  "Evaluates every form in a string. Returns the value of the last one."
  [source]
  (let [result nil]
    (each (fn [form] (set! result (eval form))) (read-all source))
    result))
