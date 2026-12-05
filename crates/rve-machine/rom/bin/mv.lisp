(defn mv
  "Moves or renames a file."
  [from to]
  (let [text (fs/read (path from))]
    (when (not text) (error (str "no such file: " from)))
    (fs/write (path to) text)
    (fs/delete (path from))
    nil))
