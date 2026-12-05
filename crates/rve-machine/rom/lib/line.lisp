; Reading a line of text from the keyboard.

(def *history* [])

(defn read-line
  "Shows a prompt and reads one line from the keyboard.
Left, right, home and end move; up and down recall earlier lines.
An optional second argument is the colour of the prompt."
  [prompt & options]
  (let [size (term/size) w (nth size 0) h (nth size 1)
        x0 0 y0 0
        buf "" cur 0 shown 0 done false
        hist (count *history*)
        show-prompt (fn []
                      (let [was (term/color)]
                        (term/color (or (first options) (nth was 0)))
                        (term/write prompt)
                        (term/color (nth was 0)))
                      (let [at (term/pos)]
                        (set! x0 (nth at 0))
                        (set! y0 (nth at 1))
                        (set! shown 0)))
        redraw (fn []
                 ; One cell more than the text, for the cursor after it.
                 (let [len (count buf)
                       cells (+ 1 (max len shown))
                       last-row (+ y0 (quot (+ x0 cells -1) w))]
                   ; Writing past the bottom scrolls; the start moves up.
                   (when (>= last-row h)
                     (set! y0 (- y0 (- last-row (- h 1)))))
                   (term/move x0 y0)
                   (term/write buf (pad-right "" (- cells len)))
                   (set! shown len)
                   (let [at (+ x0 cur)]
                     (term/move (rem at w) (+ y0 (quot at w))))))
        to-end (fn []
                 (set! cur (count buf))
                 (redraw))
        edit (fn [text at]
               (set! buf text)
               (set! cur at))]
    (show-prompt)
    (term/cursor true)
    (while (not done)
      (redraw)
      (let [event (receive [:char :key :paste :notice])
            kind (nth event 0)
            data (nth event 1)]
        (cond
          (= kind :key)
          (case data
            "enter" (set! done true)
            "backspace" (when (> cur 0)
                          (edit (str (slice buf 0 (- cur 1)) (slice buf cur)) (- cur 1)))
            "delete" (edit (str (slice buf 0 cur) (slice buf (+ cur 1))) cur)
            "left" (set! cur (max 0 (- cur 1)))
            "right" (set! cur (min (count buf) (+ cur 1)))
            ["home" "ctrl-a"] (set! cur 0)
            ["end" "ctrl-e"] (set! cur (count buf))
            "ctrl-u" (edit "" 0)
            "up" (when (> hist 0)
                   (set! hist (- hist 1))
                   (edit (nth *history* hist) (count (nth *history* hist))))
            "down" (when (< hist (count *history*))
                     (set! hist (+ hist 1))
                     (let [text (nth *history* hist "")]
                       (edit text (count text))))
            nil)

          ; Something the system wants the user to see: show it above
          ; the line being typed.
          (= kind :notice)
          (let [at cur]
            (to-end)
            (term/write "\n")
            (print-error data)
            (show-prompt)
            (set! cur at))

          true
          (let [text (replace data "\n" " ")]
            (edit (str (slice buf 0 cur) text (slice buf cur)) (+ cur (count text)))))))
    (to-end)
    (term/cursor false)
    (term/write "\n")
    (when (and (not (empty? (trim buf))) (not= buf (last *history*)))
      (push! *history* buf)
      (when (> (count *history*) 50) (del! *history* 0)))
    buf))

(defn read-key
  "Waits for a key press and returns its name: a character, or a name such
as \"enter\" or \"ctrl-s\"."
  []
  (nth (receive [:char :key]) 1))
