//! The language as a program sees it.

use rve_lisp::{Limits, NoHost, Vm};

/// Evaluates `source` in a fresh machine and prints the last value.
fn eval(source: &str) -> String {
    let mut vm = Vm::new(Limits::default());
    match vm.boot(&mut NoHost, source) {
        Ok(value) => vm.repr(value),
        Err(error) => format!("error: {error}"),
    }
}

#[track_caller]
fn check(source: &str, expected: &str) {
    assert_eq!(eval(source), expected, "{source}");
}

#[test]
fn reads_and_prints_data() {
    check("42", "42");
    check("-7", "-7");
    check("0xff", "255");
    check("3.5", "3.5");
    check("1e3", "1000.0");
    check("\"a\\nb\"", "\"a\\nb\"");
    check(":name", ":name");
    check("'sym", "sym");
    check("'(1 (2 3) [4 5] {:a 1})", "(1 (2 3) [4 5] {:a 1})");
    check("()", "nil");
    check("[1, 2, 3] ; commas are white space", "[1 2 3]");
    check("'(a . b)", "(a . b)");
}

#[test]
fn reports_syntax_errors_with_a_position() {
    assert_eq!(eval("(+ 1"), "error: 1:5: missing ')' for the form opened at 1:1");
    assert_eq!(eval("\n  )"), "error: 2:4: unexpected ')'");
    assert_eq!(eval("{:a}"), "error: 1:5: a table needs an even number of forms");
    check("(complete? \"(+ 1\")", "false");
    check("(complete? \"(+ 1)\")", "true");
    check("(complete? \")\")", "true");
}

#[test]
fn arithmetic() {
    check("(+ 1 2 3)", "6");
    check("(- 10 3 2)", "5");
    check("(- 4)", "-4");
    check("(* 2 3.0)", "6.0");
    check("(/ 6 3)", "2");
    check("(/ 7 2)", "3.5");
    check("(quot 7 2)", "3");
    check("(rem -7 2)", "-1");
    check("(mod -7 2)", "1");
    check("(< 1 2 3)", "true");
    check("(< 1 3 2)", "false");
    check("(= 1 1.0)", "true");
    check("(= \"a\" \"a\")", "true");
    check("(= [1 [2]] [1 [2]])", "true");
    check("(= '(1 2) [1 2])", "false");
    check("(max 1 5 3)", "5");
    check("(floor 2.7)", "2");
    check("(pow 2 10)", "1024");
    check("(int \"42\")", "42");
    check("(int \"x\")", "nil");
    check("(/ 1 0)", "error: /: division by zero");
    check("(+ 9223372036854775807 1)", "error: +: integer overflow");
    check("(+ 1 \"a\")", "error: +: expected a number, got string");
}

#[test]
fn definitions_and_closures() {
    check("(def x 5) (* x x)", "25");
    check("(defn add [a b] (+ a b)) (add 2 3)", "5");
    check("(let [a 1 b (+ a 1)] [a b])", "[1 2]");
    check("((fn [& xs] xs) 1 2 3)", "(1 2 3)");
    check("((fn [a & xs] [a xs]) 1)", "[1 nil]");
    // A counter: the closure and the caller share one variable.
    check(
        "(defn counter [] (let [n 0] (fn [] (set! n (+ n 1)) n)))
         (def c (counter)) (c) (c) [(c) ((counter))]",
        "[3 1]",
    );
    // Closures made in a loop each capture their own variable.
    check("(def fs []) (dotimes [i 3] (let [j i] (push! fs (fn [] j)))) (map (fn [f] (f)) fs)", "[0 1 2]");
    // Captured through two levels.
    check("(defn outer [a] (fn [b] (fn [c] (+ a b c)))) (((outer 1) 2) 3)", "6");
    // An assigned parameter captured by a closure.
    check("(defn f [n] (let [g (fn [] (set! n (* n 2)))] (g) (g) n)) (f 3)", "12");
    check("(add 1)", "error: undefined: add");
    check("(defn add [a b] (+ a b)) (add 1)", "error: add: expected 2 arguments, got 1");
    check("(1 2)", "error: not a function: 1");
}

#[test]
fn control_flow() {
    check("(if nil 1 2)", "2");
    check("(if 0 1 2)", "1");
    check("(if false 1)", "nil");
    check("(and 1 2 3)", "3");
    check("(and 1 nil 3)", "nil");
    check("(or nil false 3)", "3");
    check("(or)", "nil");
    check("(and)", "true");
    check("(cond false 1 nil 2 true 3)", "3");
    check("(case 3 1 :one [2 3] :few :many)", ":few");
    check("(case 9 1 :one [2 3] :few :many)", ":many");
    check("(case :b :a 1 :b 2)", "2");
    check("(let [i 0 s 0] (while (< i 5) (set! s (+ s i)) (set! i (+ i 1))) s)", "10");
    check("(when-let [x (get {:a 1} :a)] (+ x 1))", "2");
    check("(-> 5 (- 2) inc)", "4");
    check("(->> [1 2 3] (map inc) (reduce + 0))", "9");
}

#[test]
fn tail_calls_do_not_grow_the_stack() {
    check("(defn count-down [n] (if (= n 0) :done (count-down (- n 1)))) (count-down 100000)", ":done");
    check(
        "(defn even2? [n] (if (= n 0) true (odd2? (- n 1))))
         (defn odd2? [n] (if (= n 0) false (even2? (- n 1))))
         (even2? 50001)",
        "false",
    );
    // Without a tail call the depth limit applies, and can be caught.
    check("(defn deep [n] (+ 1 (deep n))) (try (deep 1) (catch e e))", "\"stack overflow\"");
}

#[test]
fn errors_can_be_caught() {
    check("(try (error :boom) (catch e [:caught e]))", "[:caught :boom]");
    check("(try (+ 1 nil) (catch e e))", "\"+: expected a number, got nil\"");
    check("(try 1 2 (catch e :no))", "2");
    check("(defn f [] (error {:code 7})) (try (f) (catch e (:code e)))", "7");
    // The handler sees the stack as it was when `try` began.
    check("(let [a 1] (+ a (try (+ 10 (error 5)) (catch e e))))", "6");
    check("(try (try (error 1) (catch e (error (+ e 1)))) (catch e e))", "2");
    check("(error \"plain\")", "error: plain");
}

#[test]
fn macros() {
    check("(defmacro twice [x] `(do ~x ~x)) (def n 0) (twice (set! n (+ n 1))) n", "2");
    check("(macroexpand '(when a b c))", "(if a (do b c) nil)");
    check("`(1 ~(+ 1 1) ~@(list 3 4) [5 ~(+ 3 3)] {:k ~(+ 3 4)})", "(1 2 3 4 [5 6] {:k 7})");
    check(
        "(defmacro swap! [a b] (let [t (gensym)] `(let [~t ~a] (set! ~a ~b) (set! ~b ~t)))) (def x 1) (def y 2) (swap! x y) [x y]",
        "[2 1]",
    );
    // A local binding hides a macro of the same name.
    check("(let [when (fn [a b] [a b])] (when 1 2))", "[1 2]");
    check("(defmacro bad [] (error \"no\")) (bad)", "error: while expanding bad: no");
    check("(defmacro spin [] (while true nil)) (spin)", "error: while expanding spin: evaluation took too long");
}

#[test]
fn collections() {
    check("(first '(1 2))", "1");
    check("(rest [1 2 3])", "(2 3)");
    check("(cons 0 '(1))", "(0 1)");
    check("(count \"héllo\")", "5");
    check("(nth [1 2 3] 1)", "2");
    check("(nth \"abc\" 2)", "\"c\"");
    check("(nth [1] 5 :none)", ":none");
    check("(nth [1] 5)", "error: nth: index 5 is out of range");
    check("(get {:a 1} :b 0)", "0");
    check("(:a {:a 1})", "1");
    check("(:b {:a 1} 9)", "9");
    check("(def t {}) (put! t \"k\" 1) (put! t :k 2) (put! t 1.0 3) [(get t \"k\") (get t 1) (count t)]", "[1 3 3]");
    check("(def v [1]) (push! v 2 3) (put! v 0 9) (pop! v) v", "[9 2]");
    check("(keys {:b 1 \"a\" 2 3 4})", "[3 \"a\" :b]");
    check("(del! {:a 1 :b 2} :a)", "{:b 2}");
    check("(concat [1] '(2) nil [3])", "(1 2 3)");
    check("(reverse [1 2 3])", "[3 2 1]");
    check("(range 3)", "(0 1 2)");
    check("(range 5 0 -2)", "(5 3 1)");
    check("(slice [1 2 3 4] 1 3)", "[2 3]");
    check("(sort [3 1 2])", "[1 2 3]");
    check("(sort '(\"b\" \"a\"))", "(\"a\" \"b\")");
    check("(sort-by count [\"ccc\" \"a\" \"bb\"])", "[\"a\" \"bb\" \"ccc\"]");
    check("(map inc '(1 2))", "(2 3)");
    check("(filter odd? [1 2 3])", "[1 3]");
    check("(reduce + 0 (range 101))", "5050");
    check("(some even? [1 3 4])", "true");
    check("(every? even? [2 4])", "true");
    check("(find (fn [x] (> x 1)) [1 2 3])", "2");
    check("(index-of [:a :b] :b)", "1");
    check("(for [x [1 2]] (* x x))", "[1 4]");
    check("(def seen []) (each (fn [k v] (push! seen [k v])) {:a 1 :b 2}) seen", "[[:a 1] [:b 2]]");
    check("((partial + 1 2) 3)", "6");
    check("(apply + 1 [2 3])", "6");
    // A vector that contains itself can still be printed.
    check("(def v [1]) (push! v v) (< (count (pr-str v)) 1000)", "true");
}

#[test]
fn strings() {
    check("(str \"a\" 1 :k nil 2.0)", "\"a1:k2.0\"");
    check("(pr-str \"a\" [\"b\"])", "\"\\\"a\\\" [\\\"b\\\"]\"");
    check("(split \"a,b,,c\" \",\")", "[\"a\" \"b\" \"\" \"c\"]");
    check("(join \", \" [1 2 3])", "\"1, 2, 3\"");
    check("(upper \"abc\")", "\"ABC\"");
    check("(trim \"  x \")", "\"x\"");
    check("(slice \"hello\" 1 3)", "\"el\"");
    check("(index-of \"hello\" \"ll\")", "2");
    check("(replace \"a-b\" \"-\" \"+\")", "\"a+b\"");
    check("(pad-left 7 3)", "\"  7\"");
    check("(starts-with? \"hello\" \"he\")", "true");
    check("(char-code \"A\")", "65");
    check("(char 955)", "\"λ\"");
    check("(name :key)", "\"key\"");
    check("(symbol \"x\")", "x");
}

#[test]
fn code_is_data() {
    check("(eval '(+ 1 2))", "3");
    check("(eval (read-string \"(* 2 21)\"))", "42");
    check("(read-all \"1 (2) x\")", "(1 (2) x)");
    check("(load-string \"(def a 2) (def b 3) (* a b)\")", "6");
    check("(def form (list '+ 1 2)) (eval form)", "3");
    check("(read-string \"(\")", "error: read-string: 1:2: missing ')' for the form opened at 1:1");
}
