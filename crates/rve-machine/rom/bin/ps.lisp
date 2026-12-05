(defn ps
  "Lists the running processes."
  []
  (each (fn [pid]
          (print (pad-left pid 4)
                 (cond (= pid (self)) "shell (this one)"
                       (= pid (focus)) "has the keyboard"
                       true "")))
        (processes)))
