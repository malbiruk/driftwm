def test_state_lists_a_new_window_only_once_it_is_placed(rig):
    # Every snapshot from the moment the client starts: the per-frame stream
    # and a tight request loop, so a listing that never reaches a frame
    # still shows.
    trace = rig.trace(seconds=4, launch="foot --app-id rig-placed", poll=True)

    listings = [(t, src, w) for t, src, s in
                ((r["t"], r["src"], r["state"]) for r in trace if "state" in r)
                for w in s["windows"] if w["app_id"] == "rig-placed"]
    assert listings, "the window never showed up"
    placed = rig.wait_window(app_id="rig-placed")
    early = [(t, src, w["position"], w["size"]) for t, src, w in listings
             if (w["position"], w["size"]) != (placed["position"], placed["size"])]
    assert early == [], f"listed before it was placed (placed: {placed})"
