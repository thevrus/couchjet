"""Oracle for rp hevc-refs: reads ffmpeg `-v trace ... -bsf:v trace_headers` output on stdin and
prints, per access unit (ffmpeg packet), what the slice headers say:

    type=<nal type of the first slice> slices=<slice segment count> lsb=<slice_pic_order_cnt_lsb | -> rps=<delta>:<used>,...

`delta` is the RPS entry's POC delta to the current picture, negative pictures nearest first,
then positive ones; `used` is used_by_curr_pic. An IDR has `lsb=- rps=-`. A slice header that
selects an SPS RPS by index is resolved from the SPS's own trace, including inter-RPS
prediction (H.265 7.4.8). Written from the spec and the trace, not from hevc_refs.rs. With the argument `poc` it instead
filters the decoder's debug log down to the POC of each picture, in decoding order.
"""
import re
import sys

LINE = re.compile(r".*\[trace_headers @ [^\]]+\] (\d+)\s+(\S+)\s+[01]* = (-?\d+)\s*$")
SECTION = re.compile(r".*\[trace_headers @ [^\]]+\] ([A-Z][A-Za-z ]+)$")
PACKET = re.compile(r".*\[trace_headers @ [^\]]+\] Packet:")


def derive_rps(f, prev_sets):
    """f: the st_ref_pic_set's parsed fields. Returns [(delta, used)] in decoding order."""
    if f.get("inter"):
        ref = prev_sets[len(prev_sets) - 1 - f.get("delta_idx_minus1", 0)]
        d_rps = (1 - 2 * f["delta_rps_sign"]) * (f["abs_delta_rps_minus1"] + 1)
        # ref is ([neg (delta, used)...], [pos ...]) sorted nearest first.
        ref_deltas = [d for d, _ in ref[0]] + [d for d, _ in ref[1]]
        n_ref = len(ref_deltas)
        used = f["used"]
        use_delta = f["use_delta"]
        out = []  # (delta, used)
        for j in range(n_ref + 1):
            if not used.get(j, 0) and not use_delta.get(j, 1):
                continue
            d = d_rps if j == n_ref else ref_deltas[j] + d_rps
            if d == 0:
                continue
            out.append((d, used.get(j, 0)))
        neg = sorted([e for e in out if e[0] < 0], key=lambda e: -e[0])
        pos = sorted([e for e in out if e[0] > 0], key=lambda e: e[0])
        return (neg, pos)
    neg, acc = [], 0
    for i in range(f["num_negative_pics"]):
        acc -= f["s0_minus1"][i] + 1
        neg.append((acc, f["s0_used"][i]))
    pos, acc = [], 0
    for i in range(f["num_positive_pics"]):
        acc += f["s1_minus1"][i] + 1
        pos.append((acc, f["s1_used"][i]))
    return (neg, pos)


def new_rps_fields():
    return {"inter": 0, "used": {}, "use_delta": {}, "s0_minus1": {}, "s0_used": {}, "s1_minus1": {}, "s1_used": {}}


def feed_rps(f, name, idx, val):
    if name == "inter_ref_pic_set_prediction_flag":
        f["inter"] = val
    elif name == "delta_idx_minus1":
        f["delta_idx_minus1"] = val
    elif name == "delta_rps_sign":
        f["delta_rps_sign"] = val
    elif name == "abs_delta_rps_minus1":
        f["abs_delta_rps_minus1"] = val
    elif name == "used_by_curr_pic_flag":
        f["used"][idx] = val
    elif name == "use_delta_flag":
        f["use_delta"][idx] = val
    elif name == "num_negative_pics":
        f["num_negative_pics"] = val
    elif name == "num_positive_pics":
        f["num_positive_pics"] = val
    elif name == "delta_poc_s0_minus1":
        f["s0_minus1"][idx] = val
    elif name == "used_by_curr_pic_s0_flag":
        f["s0_used"][idx] = val
    elif name == "delta_poc_s1_minus1":
        f["s1_minus1"][idx] = val
    elif name == "used_by_curr_pic_s1_flag":
        f["s1_used"][idx] = val
    else:
        return False
    return True


def poc_main():
    """`poc` mode: reads `ffmpeg -threads 1 -v debug` output, prints the POC of each decoded
    picture in decoding order (the decoder's own "Decoded frame with POC" lines; the first
    line of a probe decoder instance is dropped)."""
    found = [re.match(r".*\[hevc @ (\S+)\] Decoded frame with POC -?\d+/(-?\d+)", l) for l in sys.stdin]
    found = [m.groups() for m in found if m]
    last = found[-1][0]
    for ptr, poc in found:
        if ptr == last:
            print(poc)


def main():
    sps_sets = []  # resolved SPS RPSs, in order
    sps_cur = None
    packets = []
    cur = None
    section = None
    sl = None
    for line in sys.stdin:
        line = line.rstrip("\n")
        if PACKET.match(line):
            cur = []
            packets.append(cur)
            continue
        m = LINE.match(line)
        if not m:
            s = SECTION.match(line)
            if s:
                section = s.group(1).strip()
                if section == "Sequence Parameter Set":
                    sps_sets = []
                    sps_cur = None
                if section == "Slice Segment Header":
                    sl = {"rps": new_rps_fields(), "first": None, "type": None, "nal_type": None,
                          "lsb": None, "sps_flag": 1, "idx": 0, "num_neg_seen": False}
                    if cur is not None:
                        cur.append(sl)
            continue
        _, raw, val = m.groups()
        val = int(val)
        mm = re.match(r"(\w+)(?:\[(\d+)\])?$", raw)
        name, idx = mm.group(1), int(mm.group(2)) if mm.group(2) else 0
        if section == "Sequence Parameter Set":
            if name == "inter_ref_pic_set_prediction_flag" or (name == "num_negative_pics" and sps_cur is None):
                # A set starts at its inter flag, or (set 0 has no flag) at num_negative_pics.
                if sps_cur is not None:
                    sps_sets.append(derive_rps(sps_cur, sps_sets))
                sps_cur = new_rps_fields()
            if sps_cur is not None:
                if name == "long_term_ref_pics_present_flag":
                    sps_sets.append(derive_rps(sps_cur, sps_sets))
                    sps_cur = None
                else:
                    feed_rps(sps_cur, name, idx, val)
            continue
        if section != "Slice Segment Header" or sl is None:
            continue
        if name == "nal_unit_type":
            sl["nal_type"] = val
        elif name == "first_slice_segment_in_pic_flag":
            sl["first"] = val
        elif name == "slice_pic_order_cnt_lsb":
            sl["lsb"] = val
        elif name == "short_term_ref_pic_set_sps_flag":
            sl["sps_flag"] = val
        elif name == "short_term_ref_pic_set_idx":
            sl["idx"] = val
        else:
            feed_rps(sl["rps"], name, idx, val)
    for pk in packets:
        if not pk:
            continue
        first = pk[0]
        if first["lsb"] is None:
            rps = "-"
            lsb = "-"
        else:
            lsb = first["lsb"]
            if first["sps_flag"]:
                neg, pos = sps_sets[first["idx"]]
            else:
                neg, pos = derive_rps(first["rps"], sps_sets)
            rps = ",".join(f"{d}:{u}" for d, u in neg + pos) or "none"
        print(f"type={first['nal_type']} slices={len(pk)} lsb={lsb} rps={rps}")


if sys.argv[1:] == ["poc"]:
    poc_main()
else:
    main()
