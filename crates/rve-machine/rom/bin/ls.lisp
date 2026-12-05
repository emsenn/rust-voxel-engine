(defn ls
  "Lists a directory. Directories are shown with a trailing slash."
  [& args]
  (let [dir (path (or (first args) "."))]
    (each (fn [name]
            (term/color (if (ends-with? name "/") :bright-blue :white))
            (print name))
          (fs/list dir))
    (term/color :white)
    nil))
