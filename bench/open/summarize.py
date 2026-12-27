import sys, statistics as st, collections
rows=collections.defaultdict(list)
for f in sys.argv[1:]:
    for l in open(f):
        c,k,b,s,r,e,ms,refs,state=l.rstrip('\n').split('\t')
        rows[(c,k,s,b)].append((int(e),int(ms),refs,state))
print("| cond | kind | site | before ok | after ok | before median ms | after median ms | after snapshot refs / links (median) | readyState after |")
print("|---|---|---|---|---|---|---|---|---|")
keys=sorted({k[:3] for k in rows}, key=lambda k:(k[0],k[1],k[2]))
for c,k,s in keys:
    b=rows[(c,k,s,'before')]; a=rows[(c,k,s,'after')]
    ok=lambda x: f"{sum(1 for r in x if r[0]==0)}/{len(x)}"
    med=lambda x: int(st.median([r[1] for r in x]))
    refs=[int(r[2]) for r in a if r[2].isdigit()]
    states=",".join(sorted({r[3] for r in a}))
    print(f"| {c} | {k} | {s} | {ok(b)} | {ok(a)} | {med(b)} | {med(a)} | {int(st.median(refs)) if refs else '-'} | {states} |")
