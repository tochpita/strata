"""Builds samples/bookshop.db: a small made-up bookshop, with a few deleted reviews left to recover."""
import sqlite3, random, os
random.seed(7)
P = os.path.join(os.path.dirname(__file__), "bookshop.db")
if os.path.exists(P): os.remove(P)
con = sqlite3.connect(P)
con.execute("pragma secure_delete = off")
syl = "ka lo mi ra ne to vi sa pe lu da ri mo ze an el or is un".split()
name = lambda k=2: "".join(random.choice(syl) for _ in range(k)).title()
adj = "Silent Hidden Last Crimson Quiet Northern Broken Golden Distant Paper Iron Glass Winter Salt".split()
noun = "Garden River Clock Lantern Harbor Orchard Archive Engine Mountain Letter Island Compass Library Tide".split()
con.executescript("""
create table authors (id integer primary key, name text not null, born int, country text);
create table books (id integer primary key, title text not null, author_id int references authors(id), year int, price real, isbn text unique, cover blob);
create table customers (id integer primary key, name text, email text unique, joined text);
create table orders (id integer primary key, customer_id int references customers(id), placed_at text, total real);
create table order_items (order_id int, book_id int, qty int, primary key (order_id, book_id)) without rowid;
create table reviews (id integer primary key, book_id int, customer_id int, stars int, body text, created_at text);
create index books_author on books(author_id);
create index orders_customer on orders(customer_id, placed_at);
create index reviews_book on reviews(book_id, stars);
""")
countries = ["Portugal", "Japan", "Kenya", "Chile", "Norway", "India", "Canada", "Poland", "Vietnam", "Egypt"]
for a in range(120):
    con.execute("insert into authors (name, born, country) values (?, ?, ?)", (f"{name()} {name(3)}", random.randint(1900, 1995), random.choice(countries)))
# A tiny valid PNG as a stand-in cover for a few books
png = bytes.fromhex("89504e470d0a1a0a0000000d4948445200000010000000100806000000" "1ff3ff61") + os.urandom(180)
for b in range(900):
    con.execute("insert into books (title, author_id, year, price, isbn, cover) values (?, ?, ?, ?, ?, ?)",
        (f"The {random.choice(adj)} {random.choice(noun)}", random.randint(1, 120), random.randint(1950, 2026), round(random.uniform(4, 60), 2), f"978-{random.randint(10**9, 10**10 - 1)}", png if b % 40 == 0 else None))
for c in range(1500):
    n = f"{name()} {name(3)}"
    con.execute("insert into customers (name, email, joined) values (?, ?, ?)", (n, f"{n.split()[0].lower()}.{c}@example.org", f"20{random.randint(15, 26)}-{random.randint(1, 12):02d}-{random.randint(1, 28):02d}"))
for o in range(4000):
    con.execute("insert into orders (customer_id, placed_at, total) values (?, ?, ?)", (random.randint(1, 1500), f"2026-{random.randint(1, 11):02d}-{random.randint(1, 28):02d}", 0))
    for b in random.sample(range(1, 901), random.randint(1, 4)):
        con.execute("insert into order_items values (?, ?, ?)", (o + 1, b, random.randint(1, 3)))
con.execute("update orders set total = (select round(sum(b.price * i.qty), 2) from order_items i join books b on b.id = i.book_id where i.order_id = orders.id)")
good = ["Could not put it down.", "Beautifully written, slow in the middle.", "The ending surprised me.", "A gift for my sister, she loved it.", "Better than the author's last one.", "Characters felt real."]
bad = ["Arrived with a torn cover.", "Two stars, the plot went nowhere.", "Not what the blurb promised.", "I want a refund, honestly."]
for r in range(2500):
    stars = random.choice([1, 2, 3, 4, 5, 5, 4])
    con.execute("insert into reviews (book_id, customer_id, stars, body, created_at) values (?, ?, ?, ?, ?)",
        (random.randint(1, 900), random.randint(1, 1500), stars, random.choice(good if stars >= 3 else bad) + " " + " ".join(random.choice(syl) for _ in range(random.randint(0, 30))), f"2026-{random.randint(1, 11):02d}-{random.randint(1, 28):02d}"))
con.commit()
# An import log that was dropped afterwards: its pages go to the freelist.
con.execute("create table import_log (id integer primary key, at text, line text)")
con.executemany("insert into import_log (at, line) values (?, ?)", [(f"2026-11-{random.randint(1, 28):02d}", "imported " + " ".join(random.choice(syl) for _ in range(40))) for _ in range(1200)])
con.commit()
con.execute("drop table import_log")
# Someone "cleaned up" the bad reviews. They're gone from the table, but not from the file.
con.execute("delete from reviews where stars <= 2")
con.commit()
con.close()

# The last day of trading happened in WAL mode and was never checkpointed: those transactions live only in
# bookshop.db-wal. Strata replays them as a row-level history.
import shutil
con = sqlite3.connect(P, isolation_level=None)
con.execute("pragma journal_mode=wal")
con.execute("pragma wal_autocheckpoint=0")
def tx(*sql):
    con.execute("begin")
    for q in sql:
        con.execute(*q) if isinstance(q, tuple) else con.execute(q)
    con.execute("commit")
tx(("insert into orders (customer_id, placed_at, total) values (17, '2026-12-01', 46.5)",),
   "insert into order_items select (select max(id) from orders), 12, 1",
   "insert into order_items select (select max(id) from orders), 431, 2")
tx("update customers set email = 'm.okafor@protonmail.example' where id = 230")
tx("update books set price = round(price * 1.1, 2) where id % 36 = 0")
tx("delete from reviews where id in (select id from reviews where stars = 3 and book_id < 60 limit 3)")
tx("update orders set total = 0 where id = 1234")
tx("delete from order_items where order_id in (select id from orders where customer_id = 999)",
   "delete from orders where customer_id = 999", "delete from customers where id = 999")
for f in ("", "-wal"):
    shutil.copy(P + f, P + f + ".keep")
con.close()  # checkpoints and deletes the WAL, so restore the copies
for f in ("", "-wal"):
    shutil.move(P + f + ".keep", P + f)
if os.path.exists(P + "-shm"):
    os.remove(P + "-shm")
print(os.path.getsize(P), os.path.getsize(P + "-wal"))
