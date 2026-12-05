; A full-screen text editor.
;
; The whole file is a vector of lines. After each key the editor redraws the
; line that changed, or everything if lines moved.

(defn edit
  "Edits a file.
ctrl-s saves. ctrl-e saves and evaluates the file, so that what it
defines takes effect at once. ctrl-q leaves."
  [file]
  (let [file (path file)
        lines (split (or (fs/read file) "") "\n")
        size (term/size) w (nth size 0) h (- (nth size 1) 1)
        cx 0 cy 0 top 0 left 0
        dirty false message "ctrl-s save  ctrl-e evaluate  ctrl-q leave"
        going true redraw true confirm false

        line (fn [] (nth lines cy))
        set-line (fn [text] (put! lines cy text) (set! dirty true))

        draw-row (fn [y]
                   (term/move 0 y)
                   (let [i (+ top y)]
                     (if (< i (count lines))
                       (term/write (pad-right (slice (nth lines i) left (+ left w)) w))
                       (do (term/color :gray)
                           (term/write (pad-right "~" w))
                           (term/color :white)))))

        draw-status (fn []
                      (term/move 0 h)
                      (term/color :black :white)
                      (term/write (slice (pad-right (str " " file (if dirty " *" "")
                                                         "   " (+ cy 1) ":" (+ cx 1)
                                                         "   " message)
                                                    w)
                                         0 w))
                      (term/color :white :black))

        ; Keeps the cursor on screen. True if the view moved.
        follow (fn []
                 (let [moved false]
                   (when (< cy top) (set! top cy) (set! moved true))
                   (when (>= cy (+ top h)) (set! top (+ (- cy h) 1)) (set! moved true))
                   (when (< cx left) (set! left cx) (set! moved true))
                   (when (>= cx (+ left w)) (set! left (+ (- cx w) 1)) (set! moved true))
                   moved))

        indent-of (fn [text]
                    (let [n 0]
                      (while (= (nth text n "") " ") (set! n (+ n 1)))
                      n))

        insert (fn [text]
                 (set-line (str (slice (line) 0 cx) text (slice (line) cx)))
                 (set! cx (+ cx (count text))))

        break-line (fn []
                     (let [text (line)
                           pad (pad-right "" (min cx (indent-of text)))]
                       (set-line (slice text 0 cx))
                       (insert! lines (+ cy 1) (str pad (slice text cx)))
                       (set! cy (+ cy 1))
                       (set! cx (count pad))
                       (set! redraw true)))

        ; Joins line cy with the one after it.
        join-next (fn []
                    (when (< (+ cy 1) (count lines))
                      (set-line (str (line) (nth lines (+ cy 1))))
                      (del! lines (+ cy 1))
                      (set! redraw true)))

        save (fn []
               (try (do (fs/write file (join "\n" lines))
                        (set! dirty false)
                        (set! message "saved")
                        true)
                    (catch e (set! message (str "not saved: " e)) false)))

        on-key (fn [key]
                 (case key
                   "enter" (break-line)
                   "backspace" (cond
                                 (> cx 0) (do (set! cx (- cx 1))
                                              (set-line (str (slice (line) 0 cx) (slice (line) (+ cx 1)))))
                                 (> cy 0) (do (set! cy (- cy 1))
                                              (set! cx (count (line)))
                                              (join-next)))
                   "delete" (if (< cx (count (line)))
                              (set-line (str (slice (line) 0 cx) (slice (line) (+ cx 1))))
                              (join-next))
                   "tab" (insert "  ")
                   "left" (cond (> cx 0) (set! cx (- cx 1))
                                (> cy 0) (do (set! cy (- cy 1)) (set! cx (count (line)))))
                   "right" (cond (< cx (count (line))) (set! cx (+ cx 1))
                                 (< (+ cy 1) (count lines)) (do (set! cy (+ cy 1)) (set! cx 0)))
                   "up" (set! cy (max 0 (- cy 1)))
                   "down" (set! cy (min (- (count lines) 1) (+ cy 1)))
                   "pageup" (set! cy (max 0 (- cy h)))
                   "pagedown" (set! cy (min (- (count lines) 1) (+ cy h)))
                   ["home" "ctrl-a"] (set! cx 0)
                   "end" (set! cx (count (line)))
                   "ctrl-s" (save)
                   "ctrl-e" (when (save)
                              (set! message
                                    (try (do (load-string (join "\n" lines)) "evaluated")
                                         (catch e (str "error: " e)))))
                   "ctrl-q" (if (and dirty (not confirm))
                              (do (set! confirm true)
                                  (set! message "not saved. ctrl-q again to leave anyway"))
                              (set! going false))
                   nil)
                 (when (not= key "ctrl-q") (set! confirm false)))

        on-paste (fn [text]
                   (let [parts (split text "\n") n (count parts)]
                     (insert (nth parts 0))
                     (dotimes [i (- n 1)]
                       (let [tail (slice (line) cx)]
                         (set-line (slice (line) 0 cx))
                         (insert! lines (+ cy 1) (str (nth parts (+ i 1)) tail))
                         (set! cy (+ cy 1))
                         (set! cx (count (nth parts (+ i 1))))))
                     (set! redraw true)))]

    (trap-interrupt! true)
    (term/color :white :black)
    (term/cursor true)
    (while going
      (set! cx (min cx (count (line))))
      (if (or (follow) redraw)
        (dotimes [y h] (draw-row y))
        (draw-row (- cy top)))
      (set! redraw false)
      (draw-status)
      (term/move (- cx left) (- cy top))
      (let [event (receive [:char :key :paste])
            kind (nth event 0)
            data (nth event 1)]
        (cond
          (= kind :key) (on-key data)
          (= kind :char) (insert data)
          true (on-paste data))))
    (trap-interrupt! false)
    (term/clear)
    nil))
