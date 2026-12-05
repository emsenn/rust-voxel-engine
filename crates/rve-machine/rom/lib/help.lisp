; The manual, and documentation for functions.

(defn page
  "Shows text one screen at a time."
  [text]
  (let [lines (split text "\n")
        rows (- (nth (term/size) 1) 1)
        n (count lines) i 0 going true]
    (while (and going (< i n))
      (print (nth lines i))
      (set! i (+ i 1))
      (when (and (< i n) (= (rem i rows) 0))
        (term/color :black :white)
        (term/write " more: any key, q to stop ")
        (term/color :white :black)
        (let [key (read-key)]
          (term/write "\r")
          (term/clear-line)
          (when (= key "q") (set! going false)))))))

(defn help-pages []
  (let [pages (map (fn [f] (replace f ".txt" "")) (fs/list "/rom/help"))]
    (concat pages (filter (fn [d] (not (index-of pages d))) (keys (devices))))))

(defn help
  "Shows a page of the manual. Without a topic, the contents."
  [& topic]
  (let [topic (str (or (first topic) "contents"))
        file (str "/rom/help/" topic ".txt")]
    (cond
      (= topic "pages") (print (join "  " (help-pages)))
      (fs/exists? file) (page (fs/read file))
      (device/doc topic) (device-help topic)
      (bound? (symbol topic)) (doc topic)
      true (print-error (str "no help on " topic ". Try: help contents")))))

(defn device-help [name]
  (let [info (device/doc name)]
    (term/color :bright-yellow)
    (print (str name "  (" (:kind info) ")"))
    (term/color :white)
    (print (:summary info))
    (print)
    (each (fn [m]
            (term/color :bright-cyan)
            (print (str "  (device/call \"" name "\" :" (nth m 0) " ...)"))
            (term/color :white)
            (print (str "      " (nth m 1))))
          (:methods info))))

(defn doc
  "Describes a function: (doc map), or at the prompt: doc map"
  [what]
  (let [sym (cond
              (symbol? what) what
              (string? what) (symbol what)
              true (let [name (find (fn [n] (= (resolve (symbol n)) what)) (globals))]
                     (if name (symbol name) nil)))
        entry (get *docs* sym)]
    (cond
      entry (do (term/color :bright-cyan)
                (print (pr-str (cons sym (seq (nth entry 0)))))
                (term/color :white)
                (print (nth entry 1)))
      (nil? sym) (print "A function without a name.")
      (not (bound? sym)) (print-error (str sym " is not defined."))
      (native? (resolve sym)) (print (str sym " is built into the machine. See: help functions"))
      true (print (str sym " is defined, but has no description.")))))
