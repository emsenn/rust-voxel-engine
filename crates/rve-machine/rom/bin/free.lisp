(defn free
  "Shows how much memory and disk space is in use."
  []
  (let [mem (memory)]
    (print (str "memory  " (quot (nth mem 0) 1024) "K used of " (quot (nth mem 1) 1024) "K"))
    (print (str "disk    " (quot (fs/free) 1024) "K free"))))
