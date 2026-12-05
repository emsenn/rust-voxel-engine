; Lodestone LM-1 system software.
;
; This file is read when the machine is switched on. It defines the few
; things everything else needs, then `init`, the first process.
;
; Everything from here up is ordinary Lisp that you can read, copy out of
; /rom and replace. The machine itself only provides the functions listed
; under (help "system").

(defn print
  "Writes its arguments to the screen, separated by spaces, and ends the line."
  [& xs]
  (term/write (join " " xs) "\n"))

(defn load
  "Evaluates every form in a file. Returns the value of the last one."
  [file]
  (let [source (fs/read file)]
    (if source
      (load-string source)
      (error (str "no such file: " file)))))

(defn print-error
  "Writes an error message to the screen in red."
  [e]
  (let [was (term/color)]
    (term/color :bright-red)
    (print (if (string? e) e (pr-str e)))
    (term/color (nth was 0) (nth was 1))))

(defn banner []
  (term/color :bright-yellow)
  (term/write "Lodestone LM-1")
  (term/color :gray)
  (let [mem (memory)]
    (print (str "   " (quot (nth mem 1) 1024) "K memory   "
                (quot (fs/free) 1024) "K disk free   unit " (machine/id))))
  (term/color :white)
  (print "Type help for the manual.")
  (when (machine/safe-mode?)
    (term/color :bright-yellow)
    (print "Safe mode: /startup.lisp was not run.")
    (term/color :white))
  (print))

; The first process. It loads the system libraries, runs the user's startup
; file, and then keeps a shell alive: if the shell stops for any reason,
; a new one takes over the keyboard.
(defn init []
  (each load ["/rom/lib/line.lisp" "/rom/lib/shell.lisp" "/rom/lib/help.lisp"])
  ; A device may come with a library, named after the kind of device.
  (each (fn [name kind]
          (let [lib (str "/rom/lib/" kind ".lisp")]
            (when (fs/exists? lib) (load lib))))
        (devices))
  (banner)
  (when (and (not (machine/safe-mode?)) (fs/exists? "/startup.lisp"))
    (try (load "/startup.lisp")
         (catch e (print-error (str "startup.lisp: " e)))))
  (while true
    (let [pid (spawn shell)]
      (focus! pid)
      (monitor pid)
      (receive :down)
      (term/color :white :black)
      (term/cursor false))))
