; The turtle: a machine that moves, digs and builds.
;
; Every function here is a thin wrapper over (device/call "turtle" ...).
; An action takes time; the function returns when it is done.

(defn turtle/forward "Moves one block ahead. True if it moved." []
  (device/call "turtle" :forward))
(defn turtle/back "Moves one block backwards. True if it moved." []
  (device/call "turtle" :back))
(defn turtle/up "Moves one block up. True if it moved." []
  (device/call "turtle" :up))
(defn turtle/down "Moves one block down. True if it moved." []
  (device/call "turtle" :down))
(defn turtle/left "Turns a quarter to the left. Returns the new facing." []
  (device/call "turtle" :turn-left))
(defn turtle/right "Turns a quarter to the right. Returns the new facing." []
  (device/call "turtle" :turn-right))

(defn turtle/dig
  "Digs the block ahead, or the one :up, :down or :back.
Returns the name of what it dug, or nil if nothing was there."
  [& way]
  (device/call "turtle" :dig (first way)))

(defn turtle/place
  "Places a block from the inventory ahead, or :up, :down or :back.
True if it was placed, false if something is in the way."
  [name & way]
  (device/call "turtle" :place name (first way)))

(defn turtle/inspect
  "The name of the block ahead (or :up, :down, :back), or nil for none."
  [& way]
  (device/call "turtle" :inspect (first way)))

(defn turtle/scan
  "Counts the blocks within four blocks of the turtle, by name.
Takes two seconds. Good for finding ore."
  []
  (device/call "turtle" :scan))

(defn turtle/inventory "What the turtle carries: a table of names to counts." []
  (device/call "turtle" :inventory))
(defn turtle/has "How many of a block the turtle carries." [name]
  (or (get (turtle/inventory) name) 0))
(defn turtle/facing "Which way the turtle faces: :north, :east, :south or :west." []
  (device/call "turtle" :facing))
(defn turtle/position "Where the turtle is, as [x y z]." []
  (device/call "env" :position))

(defn turtle/face
  "Turns the shortest way to face :north, :east, :south or :west."
  [facing]
  (let [order [:north :east :south :west]
        turns (rem (+ 4 (- (index-of order facing) (index-of order (turtle/facing)))) 4)]
    (cond
      (= turns 1) (turtle/right)
      (= turns 2) (do (turtle/right) (turtle/right))
      (= turns 3) (turtle/left))
    facing))

(defn turtle/tunnel
  "Digs and moves ahead n times, clearing loose blocks that fall in.
Returns how far it got."
  [n]
  (let [done 0 stuck false]
    (while (and (< done n) (not stuck))
      (let [tries 0]
        (while (and (not (turtle/forward)) (< tries 8))
          (turtle/dig)
          (set! tries (+ tries 1)))
        (if (< tries 8)
          (set! done (+ done 1))
          (set! stuck true))))
    done))
