(defn run
  "Loads a Lisp file: evaluates every form in it."
  [file]
  (load (path file)))
