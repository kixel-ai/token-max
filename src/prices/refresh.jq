# Merges a models.dev fetch ($api) into the bundled catalog: the snapshot it replaces
# ($snapshot, models.json), the retired rows ($retired), the accepted upstream changes
# ($accepted) and the snapshot's fetch time ($fetched). $out picks the file to print:
# "models" for the new models.json, "retired" for the new retired.json. Fails, naming each
# suspect change, rather than print a catalog built from a fetch that looks broken.
# See docs/reference.md#prices.

# The fields pricing reads.
def keep: {family, release_date, tool_call, status, modalities: (.modalities | if . == null then null else {output} end), limit: (.limit | if . == null then null else {context} end), cost}
    | with_entries(select(.value != null));

# A rate field's path under cost, skipping the tier descriptors, whose size is no rate.
def rates: paths(numbers) | select(index("tier") | not);

# One entry per line within each provider, so a refresh diffs by model.
def lines: to_entries | sort_by(.key) | map("\(.key | tojson): \(.value | tojson)") | join(",\n");

# Removing more than this share of the snapshot's live rows reads as a broken fetch.
def max_removed_share: 0.1;

($api[0]) as $api
| if any($api[]; .models | type == "object" and length > 0) then .
  else error("models.dev catalog contains no models") end
| ($api | map_values(.models | if type == "object" then map_values(keep) else {} end)) as $new
| ($snapshot[0] | map_values(.models // {})) as $old
| ($retired[0].models) as $ret
| ($accepted[0]) as $acc
| ($fetched | rtrimstr("\n")) as $stamp

# A snapshot row is carried when it is still retired.json's row; every other row came from the
# last fetch, so only those can vanish, and they hold that ID's last known rates.
| def carried($p; $m; $row): ($ret[$p][$m] // null) as $r | $r != null and ($r | del(.fetched_at)) == $row;
  def accepted($p; $m; $change): any($acc[]; .provider == $p and .change == $change and (.model == null or .model == $m));
  [$old | to_entries[] | .key as $p | .value | to_entries[] | {p: $p, m: .key, row: .value}] as $rows
| [$rows[] | select(carried(.p; .m; .row) | not)] as $live
| [$live[] | select($new[.p][.m] == null)] as $dropped
| [$live | map(.p) | unique[] | select(($new[.] // {}) | length == 0)] as $vanished
| [$dropped[] | select(.p | IN($vanished[]) | not)] as $pruned
| [$pruned[] | select(accepted(.p; .m; "removed") | not)] as $kept
| [$rows[] | . as $o | ($new[.p][.m] // null) as $n | select($n != null)
    | (.row.cost // {}) | rates as $path | select(getpath($path) > 0 and ($n.cost // {} | getpath($path)) == 0)
    | {p: $o.p, m: $o.m, field: ($path | map(tostring) | join("."))}] as $zeroed

| ([$vanished[] | select(accepted(.; null; "removed") | not)
    | "provider \(.) vanished; accept its removal in src/prices/accepted.json or refetch"]
  + (if ($live | length) > 0 and ($kept | length) > max_removed_share * ($live | length)
     then ["\($kept | length) of \($live | length) rows vanished, more than \(max_removed_share * 100)%; accept the genuine removals in src/prices/accepted.json or refetch"]
     else [] end)
  + [$zeroed[] | select(accepted(.p; .m; "zeroed") | not)
    | "\(.p)/\(.m): cost.\(.field) changed to 0; accept it in src/prices/accepted.json or refetch"]
  + [$acc[] | . as $a
    | select(if $a.change == "removed" then
          if $a.model == null then $a.provider | IN($vanished[]) | not
          else any($pruned[]; .p == $a.provider and .m == $a.model) | not end
        elif $a.change == "zeroed" then any($zeroed[]; .p == $a.provider and ($a.model == null or .m == $a.model)) | not
        else true end)
    | "src/prices/accepted.json: \($a | tojson) \(if $a.change | IN("removed", "zeroed") then "matches no change in this fetch; remove it" else "needs a change of \"removed\" or \"zeroed\"" end)"])
  as $errors
| if $errors != [] then error($errors | join("\n")) else . end

# Each vanished row, unless accepted, joins retired.json at its last known rates. A row
# retired.json already holds unchanged keeps its date; any other is dated by the snapshot it
# came from, replacing a stale retired row for an ID that came back and left again.
| ([$dropped[] | select(accepted(.p; .m; "removed") or accepted(.p; null; "removed")) | {p, m}]) as $removed
| (reduce $removed[] as $d ($ret; del(.[$d.p][$d.m])) | with_entries(select(.value != {}))) as $ret
| (reduce $kept[] as $d ($ret;
    ($d.row | .status = "deprecated") as $row
    | if (.[$d.p][$d.m] // null | if . == null then null else del(.fetched_at) end) == $row then .
      else .[$d.p][$d.m] = {fetched_at: $stamp} + $row end)) as $ret

| if $out == "retired" then
    "{\n\"source\": \($retired[0].source | tojson),\n\"models\": {\n"
    + ($ret | to_entries | sort_by(.key)
        | map("\(.key | tojson): {\n" + (.value | map_values({fetched_at} + keep) | lines) + "\n}")
        | join(",\n"))
    + "\n}\n}"
  elif $out == "models" then
    # Retired rows fill only IDs the fetch lacks, marked deprecated so no recommendation picks them.
    (reduce ($ret | to_entries[]) as $provider ($new;
        .[$provider.key] = (($provider.value | map_values(keep | .status = "deprecated")) + (.[$provider.key] // {}))))
    | to_entries | sort_by(.key)
    | map("\(.key | tojson): {\"models\": {\n" + (.value | lines) + "\n}}")
    | "{\n" + join(",\n") + "\n}"
  else error("unknown output \($out)") end
