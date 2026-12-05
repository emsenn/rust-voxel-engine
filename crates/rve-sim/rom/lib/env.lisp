; The environment sensor: where and when the machine is.

(defn env/position "Where the machine is, as [x y z]." []
  (device/call "env" :position))
(defn env/temperature "Degrees Celsius here and now." []
  (device/call "env" :temperature))
(defn env/rainfall "Millimetres of rain this place gets in a year." []
  (device/call "env" :rainfall))
(defn env/light "Daylight, from 0.0 at night to 1.0 at noon." []
  (device/call "env" :light))
(defn env/time "The date: {:year :day :hour :season}." []
  (device/call "env" :time))
