(defn programs
  "Lists the commands available as files."
  []
  (let [names []]
    (each (fn [dir]
            (when (fs/dir? dir)
              (each (fn [f]
                      (when (ends-with? f ".lisp")
                        (push! names (replace f ".lisp" ""))))
                    (fs/list dir))))
          ["/rom/bin" "/bin"])
    (print (join "  " (sort names)))))
