(defn label
  "Shows the machine's name, or gives it one."
  [& args]
  (if (first args)
    (machine/label (join " " args))
    (print (if (empty? (machine/label)) "(no label)" (machine/label)))))
