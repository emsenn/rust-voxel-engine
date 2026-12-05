(defn rm
  "Deletes a file, or a directory and everything in it."
  [file]
  (when (not (fs/delete (path file)))
    (error (str "no such file: " file))))
