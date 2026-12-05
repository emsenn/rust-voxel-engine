(defn cat
  "Shows the contents of a file."
  [file]
  (let [text (fs/read (path file))]
    (if text (page text) (error (str "no such file: " file)))))
