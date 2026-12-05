(defn cp
  "Copies a file."
  [from to]
  (let [text (fs/read (path from))]
    (if text
      (fs/write (path to) text)
      (error (str "no such file: " from)))))
