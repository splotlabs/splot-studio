import sys
ev=sorted((int(a[0])/1e3,a[1],int(a[2])) for a in (l.split() for l in open(sys.argv[1])) if len(a)==3)  # ms
runs=[t for t,g,_ in ev if g=='run']
names={1:'inspect msg',2:'picture msg',3:'thumb msg',4:'event msg',5:'video ready'}
scan=[(t,g) for t,g,_ in ev if g.startswith('scan')]
def stat(v):
    v=sorted(v); n=len(v)
    return f"n {n:4d} sum {sum(v):7.1f} med {v[n//2]:6.2f} p95 {v[int(n*.95)]:6.2f} max {v[-1]:6.2f}" if n else 'n 0'
for i,a in enumerate(runs):
    nxt=runs[i+1] if i+1<len(runs) else 1e18
    pics=[t for t,g,_ in ev if a<=t<nxt and g=='ready']
    if not pics: continue
    b=pics[-1]; r=[e for e in ev if a<=e[0]<=b]
    print(f"run{i+1}: {len(pics)} pictures, window {b-a:.0f} ms; scan "+' '.join(f"{g}@{t-a:.0f}" for t,g in scan))
    st={}; op={}
    for t,g,n in r:
        if g=='ub': op[n]=t
        elif g=='ue' and n in op: st.setdefault(names[n],[]).append(t-op.pop(n))
        elif g=='bef': op['d']=t
        elif g=='draw' and 'd' in op: st.setdefault('draw',[]).append(t-op.pop('d'))
        elif g=='c0': op['c']=t
        elif g=='c1' and 'c' in op: st.setdefault('(convert thread)',[]).append(t-op.pop('c'))
    d=[t for t,g,_ in r if g=='bef']; st['draw start gap']=[y-x for x,y in zip(d,d[1:])]
    for k,v in sorted(st.items()): print(f"   {k:17s} {stat(v)}")
