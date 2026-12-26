#!/bin/sh
# The demo's data: a CSV of orders over HTTP that grows by three every five seconds, up to the
# newest five hundred. Any web server with a file would do.
set -eu
out=/www/orders.csv
rows=/www/.rows

# In a second file and then a rename, so that nobody ever reads half of it.
publish() {
  { echo "order_id,at,region,amount"; cat "$rows"; } > "$out.next"
  mv "$out.next" "$out"
}

add() {
  now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  awk -v from="$1" -v many="$2" -v seed="$(($(date +%s) + $1))" -v now="$now" 'BEGIN {
    srand(seed)
    split("north south east west", region, " ")
    for (n = from; n < from + many; n++)
      printf "%d,%s,%s,%.2f\n", n, now, region[1 + int(rand() * 4)], 5 + rand() * rand() * 600
  }' >> "$rows"
}

: > "$rows"
add 1 200
publish
httpd -f -p 8080 -h /www &

next=201
while sleep 5; do
  add "$next" 3
  next=$((next + 3))
  tail -n 500 "$rows" > "$rows.next" && mv "$rows.next" "$rows"
  publish
done
