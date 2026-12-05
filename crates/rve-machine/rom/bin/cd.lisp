(defn cd
  "Changes the current directory."
  [& args]
  (let [dir (path (or (first args) "/"))]
    (if (fs/dir? dir)
      (do (set! *cwd* dir) nil)
      (error (str dir " is not a directory")))))
