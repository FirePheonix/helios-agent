def calc(x,y,op):
  if op=='add': return x+y
  if op=='sub': return x-y
  if op=='mul': return x*y
  if op=='div':
    if y==0: print('err'); return
    return x/y
  print('bad op')

print(calc(10,2,'div'))
print(calc(5,0,'div'))
print(calc(3,4,'add'))
