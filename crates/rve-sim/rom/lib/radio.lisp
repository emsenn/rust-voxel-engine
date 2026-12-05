; The radio: messages between machines.

(defn radio/listen
  "Starts hearing a channel. What is heard arrives at this process."
  [channel]
  (device/call "radio" :open channel)
  (subscribe :radio)
  channel)

(defn radio/ignore "Stops hearing a channel." [channel]
  (device/call "radio" :close channel))

(defn radio/send
  "Sends data to every machine in range hearing the channel."
  [channel message]
  (device/call "radio" :send channel message))

(defn radio/receive
  "Waits for a message and returns {:channel :from :distance :message}.
With a number of ticks, gives up after that long and returns nil."
  [& timeout]
  (let [heard (if (first timeout) (receive :radio (first timeout)) (receive :radio))]
    (if heard
      {:channel (nth heard 1) :from (nth heard 2)
       :distance (nth heard 3) :message (nth heard 4)}
      nil)))
