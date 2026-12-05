(defn lsdev
  "Lists the devices attached to the machine."
  []
  (let [found (devices)]
    (if (empty? found)
      (print "No devices attached.")
      (do (each (fn [name kind] (print (pad-right name 12) kind)) found)
          (print "help NAME shows a device's manual.")))))
