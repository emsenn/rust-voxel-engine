; The shell: a Lisp prompt with a shorthand for running commands.
;
;   > (+ 1 2)            a line that starts like Lisp is evaluated
;   > ls /rom/bin        any other line is a command and its arguments,
;                        the same as (ls "/rom/bin")
;
; A command is just a function. If no function of that name is defined yet,
; the shell looks for /bin/NAME.lisp, then /rom/bin/NAME.lisp, and loads it.

(def *cwd* "/")

(defn path
  "Makes a file name absolute, relative to the current directory."
  [name]
  (fs/normalize (if (starts-with? name "/") name (str *cwd* "/" name))))

(defn command-file [name]
  (find fs/exists? [(str "/bin/" name ".lisp") (str "/rom/bin/" name ".lisp")]))

(defn command
  "The function that a command name runs, loading its file if needed."
  [name]
  (let [sym (symbol name)]
    (when (and (not (bound? sym)) (command-file name))
      (load (command-file name)))
    (if (and (bound? sym) (fn? (resolve sym)))
      (resolve sym)
      nil)))

(defn lisp-line? [line]
  (index-of "([{'`\"0123456789:-~" (slice line 0 1)))

(defn shell-eval
  "Evaluates one line the way the shell prompt does."
  [line]
  (let [line (trim line)]
    (if (lisp-line? line)
      (load-string line)
      (let [words (filter (fn [w] (not (empty? w))) (split line " "))
            f (command (first words))]
        (if f
          (apply f (rest words))
          (load-string line))))))

(defn read-form
  "Reads lines until they make up complete Lisp forms."
  [prompt]
  (let [text (read-line prompt :bright-green)]
    (while (not (complete? text))
      (set! text (str text "\n" (read-line ".. " :bright-green))))
    text))

(defn show-result [value]
  (when (not (nil? value))
    (let [text (pr-str value)]
      (term/color :bright-cyan)
      (print (if (> (count text) 1500) (str (slice text 0 1500) " ...") text))
      (term/color :white))))

(defn shell []
  (while true
    (let [line (read-form (str *cwd* "> "))]
      (when (not (empty? (trim line)))
        (try (show-result (shell-eval line))
             (catch e (print-error e)))))))
