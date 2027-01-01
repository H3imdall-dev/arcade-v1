# Answers for developers

What people who build bots, shops, sites, games and wallets on an arcade run into, taken from what the code does. `rpc.help method=<command>` has each command's own help.

## Wallet, coins, change, freeze, split, accounts

### "Pepecoin testnet is neither installed nor borrowed here" but I never asked for Pepecoin
Leave out chain and each command falls back to its own default. wallet.send, wallet.coins, wallet.split, ord.send, tx.broadcast and tx.fee use Pepecoin testnet (peptest), even on an arcade that only has other chains; psbt.send, psbt.finalize and tag.claim use ARCADE when it is usable here; dunes.send uses Dogecoin; inscribe uses the chain that writes go to now. So name it every time: wallet.send chain=doge to=... amount=...

### How do I make sure the send pays the same address and fee I showed the user?
Pass back the preview's `to` as expect_to and its `fee` as max_fee: wallet.send chain=... to=@name amount=... expect_to=<to> max_fee=<fee> send=true. If the name now points at another address, or the fee is higher, you get "this would now pay ... nothing was sent" or "the fee on ... is now ... nothing was sent". Without them nothing is compared, and max_fee must be a number in JSON: in quotes it is ignored.

### "send again with owner_changed_ok if you mean the new owner"
The @name on the ARCADE chain was released and claimed again lately. Check with the person who gave you the name that the new owner is who they mean, and only then add owner_changed_ok=true to wallet.send. Never set that flag in a bot by default, and don't lean on the warning alone: show the address a name stands for, and pass it back as expect_to.

### Which address does my change go to, and which address pays?
Without from, the wallet picks its own address with the most to spend on that chain, and the change goes back to that address's receiving address of the same type; no new change address is made. Pick one with wallet.send ... from=<address>. kind=legacy|p2sh-p2wpkh|p2wpkh|p2tr chooses the type and wins over from: from=<a legacy address> with kind=p2wpkh spends the p2wpkh coins. Only one type's coins are spent unless all_kinds=true.

### "the coin ...:0 you picked isn't spendable"
The message ends with the reason: it is frozen, or it was spent, isn't ready yet, or is kept back because it may hold an inscription or dunes. List them first with wallet.coins chain=... and pick rows with spendable true, giving their id ("txid:vout") in coins=[...]. With coins, exactly those are spent and no other, so too few gives "not enough coins ... pick more, or send less".

### A coin is frozen and I never froze it
A running mint job (a token's or a dune's) holds its coin as frozen, so that no other send spends it. It is no sign of a break-in. Let the job finish, or stop it: ord.mint_job_stop id=<id> for a token, dunes.job_stop id=<id> for dunes. Nothing more goes out then, mints already sent still finish, and the coin is the wallet's again.

### I keep the hex of a wallet.send without send and broadcast it later: are its coins held?
No, nothing is held: another send can spend the same coins meanwhile, and then the saved hex is refused. Freeze those coins with wallet.freeze until it goes out, or build the payment again when it is approved.

### How do I stop my bot from spending one particular coin?
Freeze it: wallet.freeze chain=doge coins=["<txid>:<vout>"]; frozen=false lets it go again. wallet.send leaves frozen coins out. chain is required here, and coins must be a list even for one coin. For money that a bot must never touch, use another wallet or account: freezing is a help, not a safe.

### wallet.split refused: "coins can be split on Dogecoin only for now"
wallet.split makes 2 to 25 coins of about equal value from 1 to 20 coins that sit on one address, only on Dogecoin and its test chain, and only where the chain is kept here (not borrowed). Run wallet.split chain=doge coin=<txid:vout> n=10, look at it, then add send=true. Each new coin must be at least 1 DOGE or you get "each coin would be ...: split it into fewer".

### My balance shows null (not 0) in wallet.keys
null means the arcade can't know the balance right now, not that it is empty. Run wallet.keys chain=... and read known, unknown_code and unknown_why (for example not_kept, installing, index_building, behind); last_known may hold what this arcade's own copy last read. Never turn null into 0 in your program. `balance` includes unconfirmed coins; `free` doesn't, but it adds up all address types, while one send spends one type (unless all_kinds=true) and pays the fee on top. The preview of wallet.send (without send) tells you for sure.

### My script suddenly pays from a different wallet
account.switch changes which account the whole arcade uses, so wallet, messages and groups follow it for every program on this computer. Check account.list before a payout and see which one is active; account.switch id="" goes back to the arcade's own wallet. Careful: account.signout deletes that account's words and keys from this computer. If the words aren't written down, its coins are lost.

### wallet.import: "paths_unknown", or my other wallet's words show the wrong address
wallet.import chain=... secret=<WIF or words> takes one address only (index 0), legacy unless addr_kind says p2sh-p2wpkh or p2wpkh. Words are tried at two derivation paths; when neither or both hold coins the arcade won't guess, so add paths=standard or paths=shared after comparing the candidate addresses in the error. At most 20 imported wallets per chain, and importing the same address again answers imported: false.

### My API key has "wallet", but wallet.send says it is only available on this computer
No API key can call wallet.send, wallet.split, ord.send, ord.inscribe, token20.send, token.send, dunes.send or swap.take: you get 403 "... is only available on this computer's own socket or the cookie RPC". Run the bot on the arcade's computer with the arcade command or the cookie RPC. A key can still hold other rights, for example "post" for tx.broadcast, so another way is psbt.send, sign with your own key, psbt.finalize and tx.broadcast.

### wallet.send answered a txid and hex, but nothing was paid
Without send=true it is only a preview, with sent false, and the txid is only what the payment would be. To pay, call wallet.send chain=... to=... amount=... send=true, with a real true in JSON, since the string "true" is still a preview. On an installed chain the preview's hex is already signed, so anyone who gets it can broadcast it: never log it or show it to others.

### "amount required (satoshis)" although I did pass an amount
amount must be a whole JSON number of the chain's smallest units: "amount": 150000000 is 1.5 coins, and a quoted number or 1.5 is refused. The call is wallet.send chain=doge to=<address> amount=150000000. Do the conversion with whole numbers, not floating point, and add send=true only after you have checked the preview.

### My second payment fails with "not enough coins" right after the first one
On an installed chain wallet.send spends only coins that are in a block, so the change of a payment still waiting can't be used yet. (On a borrowed chain this arcade's own waiting change can be.) Wait for a block, read wallet.keys chain=... where pending is what is arriving, or on Dogecoin make several coins beforehand with wallet.split. Don't retry in a tight loop.

### Is there a sendmany, a "send all" or my own fee rate, as in Core?
wallet.send takes one address and one amount, and has no argument for a fee rate, for sweeping everything or for taking the fee out of the amount. Pay many people with one call each, each with its own client_ref and send=true, keeping the unconfirmed change rule above in mind. To empty an address, preview an amount a little under what is free and lower it until the fee fits.

### The answer's broadcast field is missing on a borrowed chain
The two paths answer differently. An installed chain's sent payment has broadcast, while a borrowed chain has lenders, the answers of the arcades it was handed to, and its preview has no hex. Read sent, txid and fee, which both give, and follow the payment with tx.status chain=... txid=....

### I sent "frozen": "false" to wallet.freeze and the coin is still frozen
Only the JSON value false unfreezes; anything else, the string "false" included, freezes. Call wallet.freeze chain=doge coins=["<txid>:<vout>"] frozen=false and check the frozen list it answers. It doesn't check that a coin exists or is yours, so a mistyped txid is listed as frozen while the coin you meant stays spendable.

### "a wallet already exists" when I try to restore my words
wallet.create makes or restores only the arcade's first wallet. To bring in other words beside it use account.add phrase="...", which also makes that account the active one, so later payments of every program come from it. Switch back with account.switch id="", and never put recovery words in a log or a shell history.

### I lost the answer of wallet.create. Are the new words gone?
No: wallet.phrase shows the active account's words again, on this computer's socket or cookie RPC only. A restore answers phrase: null on purpose, with restored: true. Treat both answers as the money itself: don't store them in logs, tickets or a repository, and write the words down before you fund the wallet.

### I restored my words and the balance is 0, although the coins are there
The other wallet may use the other path scheme, so its addresses differ. wallet.paths check=true shows both schemes' first addresses, and wallet.other_paths lists coins found on the other ones for chains this arcade can read. wallet.other_paths_move chain=... address=... shows the move, and send=true does it; frozen coins and waiting coins stay. One move takes at most 200 coins that carry something or 300 plain ones, so repeat it until nothing is left.

## Transactions, PSBT, receipts, broadcast, the /chain RPC

### I built with psbt.send without chain, and tx.broadcast rejects the signed transaction
The two have different default chains: psbt.send and psbt.finalize use ARCADE when this arcade has it (installed or borrowed), tx.broadcast uses Pepecoin testnet. Pass the same chain to psbt.send, psbt.finalize and tx.broadcast, taking it from the `chain` field psbt.send answers. Never leave it out in code that moves coins.

### "refused: a waiting transaction already spends one of these coins" after building two PSBTs
psbt.send only builds; it reserves nothing, so two calls in a row can choose the same coins. Sign, psbt.finalize and tx.broadcast the first before you build the second, so the next build sees the coins as spent. Show the user `summary.outputs` and `summary.fee` from the build you are really going to sign.

### "couldn't build it: not enough coins" although the address has enough for the amount
The coins must cover the amount and the fee; what is left over below the dust limit goes to the fee. psbt.send only uses confirmed or waiting coins on the Legacy address of the pubkey you gave, and leaves out coins that are frozen, may hold an inscription or are not mature yet. An amount under dust is refused as "... is dust on ...". Read tx.fee chain=... for the rate and the dust, and look at total and held_back in tx.coins.

### tx.broadcast timed out. Is it safe to send the same hex again?
The same signed hex has the same txid, so sending it again can't pay twice. But the second answer can be an error although the first one worked: "already waiting", "a waiting transaction already spends one of these coins", "that transaction is already in a block", or on ARCADE that an input is spent. So don't take an error as a failure: ask tx.status with chain and txid (or explorer.tx) first. What pays twice is building and signing a new transaction.

### tx.broadcast answered pooled: false
The transaction was handed on without being put in this arcade's own pool: either an input is of a kind it can't check, or the chain is borrowed and the lenders' nodes checked it. It is not confirmed by that answer. Follow it with tx.status chain=... txid=..., and don't release goods until the state you require is reached.

### tx.resend says not_found for a transaction I broadcast
tx.resend only sends again what a send on this arcade signed itself and has a receipt for. A transaction signed elsewhere (a browser, the app after psbt.send) is sent again with tx.broadcast chain=... hex=..., so keep the hex until it confirms. tx.resend takes chain plus txid, or client_ref, and signs nothing new.

### Is a client_ref remembered forever?
No: this arcade keeps the latest 5000 receipts and drops older ones together with their client_ref. A retry with a dropped client_ref is a new send and signs a new payment. Keep your own record of order number, client_ref and txid, and check it before retrying anything old.

### "client_ref ... already signed ..., and that send answered: ... may have gone out"
The first try signed a transaction that somebody may already hold, so it is not known to have failed. Run tx.status client_ref=... and wait; send again with a new client_ref only once it is known not to have gone through. A script that reacts to any error by changing the client_ref can pay twice.

### The /chain RPC estimatefee is far higher than tx.fee on Litecoin
On a kept chain, POST /chain/<key> answers estimatefee and estimatesmartfee with a flat 0.01 coin per kB for every chain except Bitcoin and ARCADE. The arcade's own wallet uses a lower rate on several chains, which tx.fee chain=... shows in smallest units per 1000 bytes. Use tx.fee, or cap your program's fee rate.

### listunspent or listtransactions on /chain doesn't show a payment still waiting
listunspent starts at minconf 1; pass minconf 0 to include waiting outputs, and even then only the home chain (Pepecoin testnet) lists them on a kept chain. Every coin says spendable: false because this RPC holds no keys for it. For waiting payments on other chains use tx.activity {addresses, chain}.

### psbt.send ignores the coins on my SegWit address
psbt.send takes pubkey and works with that key's Legacy address only; if you also pass address it must be that one. It builds one payment to one to, with change back, and there is no multi-output build or wallet-funded PSBT as in Core. Call psbt.send chain=doge pubkey=<33 bytes hex> to=<address> amount=<smallest units>, sign it, then psbt.finalize, which finishes P2PKH inputs.

### "this arcade is building as many transactions as it takes this minute"
psbt builds are limited to 60 a minute for one address and 600 a minute in all, and psbt.finalize to 60 a minute for everybody together. Programs on this computer are counted too. Wait for the next minute, and don't rebuild on every page refresh.

### What should my signer check before it signs a PSBT an arcade built?
psbt.send answers summary.outputs, where each row has value, to and mine, and summary.fee. That summary is the builder's own word, so when the arcade isn't yours, decode the PSBT itself and compare every output and the fee with what you meant to pay. Refuse to sign anything with an output you can't explain.

### tx.coins' total is bigger than what is confirmed
total adds the unconfirmed coins to the confirmed ones, so don't credit a customer from it. Read addresses.<addr>.confirmed and each row's confirmations, and leave unconfirmed as pending. Rows under held_back (they carry, or may carry, an inscription) are not in total and neither are the ones under immature (young mining rewards). Before you credit a large payment, install the chain and wait for more blocks, and look at the paying transaction.

### "at most 500 addresses per call" and checking many deposit addresses
tx.coins chain=... addresses=[...] takes up to 500 addresses, so split a longer list into several calls. An installed chain needs the Addresses index for it. On a borrowed chain the answer says borrowed: true, and a row with backing "one_word" rests on one arcade's word, so wait or ask elsewhere before delivering.

### tx.activity shows spent 0 for a waiting payment that clearly spent something
In a waiting row, an input that spends an output of another waiting transaction is counted as 0, so spent can be too low. txid can be null in a confirmed row, and since=<height> returns only heights above it. Use tx.activity to notice movement, and tx.status or explorer.tx for the figures you book.

### tx.wait came back, but the payment isn't confirmed
tx.wait answers when the milestone is reached, when the send failed or was dropped, or when the time is up, without an error each time. Require reached true and read ended. Use tx.wait chain=... txid=... until=confirmed timeout=60; until is accepted_local, broadcast_ok, seen_in_peer_mempool or confirmed, and timeout is at most 300 seconds.

### tx.status says "dropped" or "unknown". Can I just pay again?
Not by building a new payment at once: dropped only means this arcade signed it 30 minutes ago or more and sees it in no pool or block, and somebody else may still hold it. unknown means this arcade sees nothing and never signed it, which also happens on a chain it neither keeps nor borrows. Try tx.resend chain=... txid=... first and check resent[].ok; a replacement that doesn't spend the same coins can pay twice.

### sendtoaddress, getbalance or getnewaddress says "Method not found" on /chain
POST /chain/<key> is a small read-and-broadcast subset of Core's RPC with no wallet: it has calls such as getblock, getrawtransaction, gettxout, listunspent, listtransactions, estimatefee and sendrawtransaction. Pay with wallet.send chain=... to=... amount=... send=true on /rpc or the socket (leave send=true out for a preview), and read addresses from wallet.keys.

### My client sees HTTP 500 from /chain but 200 from /rpc for errors
/chain/<key> answers a failed single call with status 500, as Core does, and a batch with 200, so read the error member of every entry. It answers only this computer, with the cookie. On an installed coin chain, sendrawtransaction of a waiting transaction answers its txid again, one already in a block gives -27, and ARCADE may refuse a repeat, so check the txid before calling it failed.

## Inscriptions, /content, estimates, libraries, collections

### My ord.inscribe says "sent", but the explorer shows nothing yet
state "sent" means every transaction has gone out, not that it is in a block. Ask ord.inscribe_status id=<id> and wait for state "confirmed" before you deliver or sell it; in_blocks and total show how far it is. "waiting" and "retrying" go on by themselves, and "refused" means stop it with ord.inscribe_cancel id=...

### I repeated ord.inscribe with a new address or content type and paid twice
The same job is recognised by the file, chain, contenttype, receiving address and the extras (metadata, metaprotocol, price, nonce). Repeating the exact same call continues it; changing any of those starts and pays for a second inscription. Without to it is the address of the account in use now, and an @name is looked up at that moment, so switching accounts or a name that moved also makes a second one. Before you retry, look at ord.inscribe_list chain=... and go on with ord.inscribe_resume id=...

### ord.inscribe_cancel: "every transaction of it is already out: it can't be stopped now"
Cancel only works while some of the inscription has not been sent; what is already out still confirms. The exception is a two-transaction inscription on Litecoin, Bitcoin or Junkcoin whose reveal has been in no pool or block for 10 minutes. Estimate and check the address first with ord.inscribe_estimate chain=... data=... to=..., because a sent inscription can't be taken back.

### "can't inscribe on X here (this wallet can write to ...)" from inscribe
inscribe writes an arcade (INSC) inscription and takes only the chains named in that message; without chain it uses the chain sends use now. A Doginal or ord inscription on a coin chain is another command, ord.inscribe chain=doge data=... encoding=base64 contenttype=..., where chain is required. Marketplaces and ord tools read the second kind, so choose before you pay.

### inscribe.estimate shows a fee and also "locked": what is locked?
locked is coin that stays in the data outputs, on top of fee, 0.01 of the chain's coin for each. Budget fee plus locked, in the answer's unit and in smallest units. The estimate is for one chain; ask again with chain=... for another.

### My HTML inscription made with inscribe can't fetch() anything
An arcade (INSC) inscription at /content/<id> is served with a policy that blocks fetch and XMLHttpRequest, even to this arcade, and also script and style written inside the page. Load scripts, styles and pictures as files from this arcade's /content/<id> instead (script src, link, img). An ord inscription has another policy: script inside the page runs, and fetch reaches /content/ only.

### /content/<id> gives my bot a different picture, or status 451
With screening on, a picture can be answered with a cover image and status 200, with an X-Arcade-Screening header saying why; refused content answers 451. Check that header before you save or hash the bytes, and fetch again later if it says it is being checked. Never treat a 200 alone as the inscription's real bytes.

### ord.send answered but the inscription did not move
Without send=true, ord.send only builds the transaction and shows its fee. Run ord.send chain=doge inscription=<id> to=<address or @tag>, check the answer, then repeat with send=true. It refuses your own address ("that is this wallet's own address") and a coin that a waiting transaction already spends.

### ord.send: "that inscription's coin also holds dunes"
On Dogecoin an inscription and dunes can sit on one coin, and sending the inscription would hand over the dunes too. dunes.send won't move them off first. Only if you mean to give both, add with_dunes=true; if the arcade couldn't check the coin, the answer carries a caution instead, so read it before sending.

### A long inscribe stopped part way. Do I pay again if I rerun it?
No: inscribe sends in batches as the chain allows, and the same bytes, type, json and chain asked again continue the same inscription. Run inscribe.status to see how many are sent and inscribe.resume id=... to send more now; it also goes on by itself. Name the same chain= again. If another account of yours started it, it goes on with that account's key, and when that is missing the message names the account to switch to. Only when it says that its pieces were signed by two accounts must the file be written anew.

### I called ord.inscribe to see the price and it inscribed
ord.inscribe and inscribe have no send argument and no preview: the call pays and writes at once, for good. Price first with ord.inscribe_estimate chain=doge data=<base64> encoding=base64 contenttype=..., or inscribe.estimate for an arcade inscription. Only when the figure is accepted call ord.inscribe chain=doge with the same arguments.

### What do fee, postage and total mean in ord.inscribe_estimate?
fee is what goes to miners over all the transactions, postage is the coin that stays with the inscription, and total adds both (plus price for a priced mint), in the chain's smallest units. rounds says how many blocks' worth of transactions it takes. It uses the rate at that moment, and ord.inscribe takes no max_fee, so leave a margin in your price.

### "at most 400000 bytes are inscribed at once on Litecoin here"
One inscription holds at most 5,000,000 bytes on Dogecoin and its testnet and 400,000 on every other chain, counted after base64 is decoded; on the Taproot chains (Litecoin, Bitcoin, Junkcoin) the reveal's own weight counts too, so a file has to stay a little under 400,000. A very large Dogecoin file is thousands of transactions and takes hours, so try it on dogetest first. ord.inscribe_estimate chain=... without data answers max_file_bytes.

### "metadata and a metaprotocol are written on Litecoin only"
They are written on the Taproot chains, which are Litecoin, Bitcoin and Junkcoin and their test chains, although the message names only Litecoin. A Doginals chain such as doge carries the content type and the body alone. There is no argument for a parent, a pointer or a batch of files in one reveal, as ord has.

### I asked for the same file again and got "already inscribed: nothing was sent again"
inscribe treats the same bytes, type, json and chain as the same job, even after it finished, so it doesn't write a second copy. For many equal Doginals or ord inscriptions give each ord.inscribe call its own nonce=<mark>, or, for a small file that fits in one reveal, use ord.mint_job chain=doge data=... count=... on a Doginals chain kept here. A retry of one copy must keep that copy's nonce, or you pay twice.

### ord id=... says there is no such inscription, but it is on Dogecoin
Without chain, ord and ord.send look on Pepecoin testnet, or whatever the arcade's home chain is. Call ord chain=doge id=<id>, with the ord index added to that chain. ord without an id answers only a count, not a list: use explorer.inscriptions, or explorer.held chain=doge address=... for one address (at most 500 per call).

### /content/<id> is 404 for a Doginal that exists
Outside an app's own page, /content serves an arcade inscription of the home chain's ledger, or an ord inscription from a chain kept here with the ord index. A borrowed chain's Doginal is not found that way. Install the chain and add the index, or read it with explorer.inscription chain=... id=....

### My ord.send preview contains a signed transaction
Without send=true, ord.send answers fee, txid and hex, and that hex is already signed: whoever has it can broadcast it and move the inscription. Don't log it or hand it to a buyer. Check inscription, to, fee and, on Dogecoin, dunes and caution, then call again with send=true.

### How do I list every inscription my bot made, and see which are unfinished?
ord.inscribe_list chain=... limit=... offset=... lists the ones asked for from this arcade, newest first, 100 by default and at most 500, with total; ord.inscribe_status without id shows only unfinished jobs. state is waiting, retrying, refused, sent, confirmed or stopped, and only confirmed means every transaction is in a block.

### Is this file already inscribed? I don't want to pay twice
Hash the exact bytes and ask explorer.find_sha chain=doge sha256=<hex>, which answers the oldest inscription with those bytes. Read checked too: it says how much of history has been hashed, so no hit is not proof that there is none. Do this before ord.inscribe, because the job check only knows what this arcade itself was asked for.

## Tokens, dunes, markets, swaps

### token20.send: "amount required" although I sent an amount
token20.send wants amount as a string in the token's own decimals, "amount": "100" or "2.5"; a JSON number, or a number in a GET address, counts as missing. to must be an address of the chain here, not an @name. Call token20.send chain=doge tick=abcd amount="2.5" to=<address>, check the answer, then add send=true. It takes no client_ref and nothing stops a second call: after a timeout look at token20.sends before you send again.

### token.send moved far too little (or too much): are units whole tokens?
token.send takes propertyid and units in the token's base units, unlike token20.send and dunes.send, which take decimal amounts. Convert with the token's decimals before you call, and check the answer of the dry run (no send) before adding send=true. These arcade-ledger tokens are only on the home chain's ledger (chain left out) or ARCADE's (chain=arc or arctest).

### token20.send answered sent: true. Has the receiver got the tokens?
Not yet: it first inscribes a transfer note to your own address, and only when a block holds it sends that coin on to the receiver. Watch token20.sends: step goes noted, then sent, then done once that send is in a block; `last` says why it is waiting. Credit an order only at done.

### "... holds the tokens but only ... it can spend ... send it some first"
When the tokens sit on another of your addresses (from=), the last step's fee is paid from that address's own coins. Send that address a little of the chain's coin, wait for it, and run token20.send again. The check happens before anything is paid.

### "Litecoin tokens are sent with a Taproot inscription, which this arcade can't write yet"
token20.send doesn't send LTC-20 (or other tokens on ord-style chains), and nothing is paid when it says so. It works for DRC-20 and PRC-20 style chains. Use a wallet that writes LTC-20 transfer notes for those.

### dunes.send: "this wallet holds X it can send, not Y" but my balance is bigger
Some coins holding the dune are left out, and the message ends with how many and why: spent by a waiting transaction, not read by the Dunes index yet, frozen, or carrying (maybe) an inscription. Wait for the block, unfreeze with wallet.freeze frozen=false, or send what it says it can. Amounts are decimals of that dune, as strings.

### dunes.send to many people: "needs a dunestone of ... bytes"
Dogecoin nodes relay only a small OP_RETURN, so one send holds only some recipients; the message says how many of yours fit. Split the list, at most 20 per call, with dunes.send dune=<name> recipients=[{"to":...,"amount":"..."}], look at it, and add send=true. Nothing is sent when it is refused.

### "that order's terms changed since you saw them: nothing was locked"
Give swap.take the legs your user saw: swap.take node=<maker> order=<id> give={...} get={...}, copied from swap.book as JSON objects. It then takes the order only if chain, kind, asset and amount of both legs still match. Without give and get, or with them as text in quotes, it takes the order on whatever terms the maker answers now.

### "... is borrowed here: a token swap needs it installed"
A token or inscription leg is only swapped where that chain is installed, so your own arcade reads what is in the lock. Install the chain in Chains & Coins, or swap a plain coin leg, which works on a borrowed chain. Nothing is locked when you get this message.

### "token swaps are not offered on X yet" or "a coin leg is at least 0.01 coin"
DRC-20 style, ledger-token and DigiDollar locks still pay a fixed 0.01 coin for their claim, so on chains where that is far above the normal fee only coin and inscription legs are offered. A coin leg has a least amount, or the lock could never be claimed or refunded. Check both before you place or take an order.

### What does a token20.send cost, and can I see it first?
Without send=true token20.send answers cost, the note it would inscribe and its two steps, and nothing is paid. cost is in the chain's smallest units and is what the note and the later send take together. Call token20.send chain=doge tick=<tick> amount="100" to=<address>, then add send=true once; it keeps no client_ref, so a repeat starts a second send.

### The tokens command shows a balance I can't send
tokens owner=<address> chain=doge answers overall and transferable for each tick. transferable is the part already bound to inscribed transfer notes, and token20.send can only use overall minus that, minus notes of its own jobs still waiting. The error "this wallet has X <tick> free to send (its address ...)" also names which address it looked at, so pass from= if the tokens sit on another.

### dunes.send with all=true sent everything, not my amount
all=true ignores amount and sends every spendable coin's worth of that dune to the one recipient. Leave all out to send a figure: dunes.send dune=<name> to=<address> amount="12.5", read the preview, then send=true. Also name the chain: without it this command means Dogecoin mainnet.

### "dunes are sent from a ... kept here with its Dunes index"
dunes.send doesn't work on a borrowed chain. Install Dogecoin and add its Dunes index in Chains & Coins, and wait until the index has read the block your coin is in. A recipients list takes amounts as strings, at most 20 rows, and replaces to and amount.

### What do I put in swap.place's give and get?
Each is an object {chain, kind, asset, amount}, with kind coin, dd, token20, token or ord and amount always a string. A coin amount is in satoshis, dd in cents, token20 in whole tokens, token in units, and for ord asset is the inscription's id. On ARCADE only the coin can be a leg.

### Is there a preview for swap.place or swap.take, and how do I cancel?
Neither has send=true: swap.place opens a public order at once, and swap.take starts locking your coins at once. An open order that was placed with its own key is taken back with swap.release order=<id> (there is no swap.cancel command); a swap already running can only finish or refund. Check both legs before the call, and pass give and get to swap.take as JSON objects: as text in quotes, or left out, they are ignored and the order is taken on whatever terms the maker answers now.

### Can my arcade be switched off while a swap is running?
Don't: your arcade itself claims the other side, and sends your refund if the maker never does. By default the maker locks for 4 hours (an offer may ask for up to 24) and the taker for twice as long, or four times as long when one side is on ARCADE, so missing those windows can lose your side. Watch swap.list until step is claimed, refunded or failed; claiming and refunding are not finished.

### What do the steps in swap.list mean?
A taker goes locking, telling, waiting, claiming, claimed, and a maker locking, locked, claiming, claimed. refunding means the refund is sent but no block holds it yet, and refunded means one does. Deliver nothing on claiming; progress shows depth and needs for each lock.

### Can a taker buy part of an order?
No: swap.take takes an order whole. To let people buy in smaller amounts, place several smaller orders, each with its own swap.place. A maker's fee is optional, maker_fee {bps, to} with at most 500 bps (5%), and is paid in what the maker gives, or in the coin received when an inscription is given.

### "a coin leg is at least ..." or a swap leaves me short by more than the amount
A coin lock holds the amount plus the fee for its later claim or refund, and there is a least amount under which it could not be paid out again. Keep some spare coin above the leg on the chain you give, and on the chain you claim. Read swap.list's step and last message when a swap sits still.

## Names, sites, deploys, @handles

### tag.check says available: false although nobody has that handle
Read `reason`: it can mean taken, a bad name, your own claim in progress, or that the chain's tags are borrowed here and no arcade keeping them could answer. In the last case try again in a minute; don't tell the user the name is gone. Ask per chain: tag.check tag=alice chain=doge.

### tag.claim answered. Is the @handle mine now?
Not yet: tag.claim starts a claim that is sent and confirmed in the background. Read tag.list until its status is confirmed or failed; before that it is checking, funding or sent, and no status is called done. A wallet gets one @handle per chain ("this wallet already has @x", or a claim "in progress"). Without chain it claims on ARCADE when usable, else on Pepecoin testnet, so pass chain= if you mean another.

### "@alice is claimed on N chains by different people ... say which"
Every chain has its own @handles, so a plain @alice can stand for different people. A bot should always use the full name, such as @alice.doge: a chain that is only borrowed here and doesn't answer in time is left out of the comparison, so a plain name that works today isn't proof that only one person has it. tag.resolve tag=alice shows the choices to a user. Never let a payment bot pick one of them.

### Paying @name in another coin fails: "... hasn't proven a ... address"
Paying a handle on a coin other than the one it was claimed on needs an address the holder has proven there, or a chain that derives the same key; the arcade never guesses. Ask them for the address and pay that, or ask them to publish their wallet proof for that coin.

### ".arcade names are off while they move onto Arcade inscriptions", arcade.name_claim refused
The old commands that write .arcade names (arcade.name_claim, arcade.site_publish, arcade.name_send) are switched off: names moved onto Arcade inscriptions, and nothing is written in the old format. A name is now claimed by an inscription on ARCADE testnet, and it moves when that inscription is sent or swapped. arcade.names still reads the names. ARCADE must be installed here, not borrowed.

### My sign-in page polls id.poll and gets "unknown" after it worked
id.poll answers done only once, with the address that signed, and then forgets the code. Save that answer on your server the moment you get it. A code from id.start also lasts only 5 minutes and works once; after that you get expired or unknown, so start a new one.

### /r/sites gives only some of the names
It is paged: /r/sites?page=0&per=50, with per from 1 to 200, and the answer carries total and pages. Loop over page until you reach pages. These site reads are public data for pages on this computer.

### My .arcade site's "live mirror" page only shows the inscribed copy or a note
A mirror page fetches the live web only after the user has allowed that host in the Browser. Until then visitors are redirected to the inscribed copy (/content/<id>), or see a note when there is none. Put an id on every mirror page so there is always something to show.

### rpc.help lists arcade.mint and arcade.inscribe, but every one answers "names are off"
The old .arcade item format is switched off for all its writers, not only names: arcade.inscribe, arcade.name_claim, arcade.site_publish, arcade.name_send, arcade.item_send, arcade.launch and arcade.mint. arcade.names, arcade.item and arcade.launch_info still read. Build new things on Arcade inscriptions (inscribe) instead.

### How do I send a .arcade name to someone now?
The name is an inscription on ARCADE testnet, so send that inscription: linsc.send inscription=<id> to=<address> chain=arctest. Without send=true it only builds it and shows the fee; check the address, then add send=true. The name goes with the inscription, so don't send one you mean to keep. It is callable only over this computer's socket or cookie RPC.

### The name command gives two different owners for one .doge name
It answers readings, one per counting rule: spec, json and doge2023, each with its own winning id and owner. Call name chain=doge name=<name.doge> on an arcade with the names index, and decide which rule your program follows before you pay anybody. Don't just take the first owner.

### /r/site/<name> answers 300 instead of the page
300 means the name has a site on more than one chain, and choices lists chain, page and holder for each. Ask again with ?chain=, or explorer.browse address=... chain=.... A looked_up_by field means holder and page are another arcade's word, not checked here, so don't use it to decide where money goes.

### "@My-Shop is not available: only a-z, 0-9 and _"
A @handle is 2 to 24 characters of a-z, 0-9 and _; capitals become small letters and a leading @ is dropped, but a hyphen or a space is refused, and some names are reserved. Run tag.check tag=my_shop chain=doge before tag.claim. Show the user the answer's full form, such as my_shop.doge, since each chain has its own handles.

### tag.claim stays at "funding" on a real chain
On a real coin chain such as Dogecoin there is no faucet: the claim's own address needs a little of that coin for the fee, and the claim's note in tag.list says which address. Send it some and leave the arcade running; it goes on by itself. Don't call tag.claim again, which answers that a claim is in progress.

### tag.claim says "proofs_wait"
An account on the standard path scheme first publishes its address for every coin, so that paying the @handle in another coin reaches its own wallet. It needs a little ARCADE and then one block. The message says which of the two it waits for; keep the arcade running and don't work around it.

### Can I lose my @handle on ARCADE?
Yes: after 365 days with no record from its owner's address, plus 30 days of grace, it is released and somebody else can claim it. ledger.tag_checkin keeps it and puts 0.1 ARCADE into the pot, and other arcade records from that address count too. Don't hard-code a name as a payment target for years; show the address and pass expect_to.

### id.poll answered chain: null. Can I pay that address?
No: chain null means a Digi-ID wallet answered with a key made for your site only, which is a sign-in identity and not a place for money, so link it to the account and ask for a payment address separately. Your server must pass what the wallet posted to id.callback address=... uri=... signature=..., and chain=... too if the wallet posted one, before id.poll turns done.

### How do I see what apps.publish will cost, and can I run it twice?
Without send=true apps.publish answers a plan with the cost and writes nothing. A file is at most 4 MB, chain defaults to ARCADE when usable and else Pepecoin testnet, and over the web API send content_b64, not a file path. A finished publication asked again answers "already published: nothing was sent again".

## API keys, web port, /rpc, socket, events, limits

### My new API key can't do anything, although I asked for "tip"
perms must be a JSON list, "perms": ["read","tip"]; a plain string is ignored and you get a key with no permissions, so check perms in the answer. tip_limit is 0 unless you set it, and a tip key with 0 can't pay anything. Make keys with apikey.create name=... perms=[...] tip_limit=<smallest units a day> over the socket or cookie RPC.

### "this key's tip limit is ... satoshis a day" although my payments failed
The amount is counted against the key's day before the command runs, so a payment that then fails still uses its share. The day is a UTC day. Check the address, balance and arguments before you call, and don't retry a failing payment in a loop.

### My JSON-RPC call got an empty answer. Did it run?
A request without "id" is a JSON-RPC notification: the command runs, and nothing is answered. A send posted that way pays and you never see the txid. Always put an id, and use named params (an object); a list gets error -32602.

### /rpc answers HTTP 200 although the command failed
Look for "error" in the body, not at the status: command errors are -32000, with a stable word in error.data.code, and even a parse error is 200. The /api/v1 web API is different: it uses 400, 401, 403, 404 and 503. In a batch, check every entry.

### 401 from /rpc after a restart
The cookie is made new at each start, so read <home>/.cookie again when you get 401 instead of keeping it in your program's config. Send it as Basic auth, the whole line __cookie__:<secret>. It can run every command, so keep it off websites and out of repositories.

### "too many connections from this address" (503)
The web port serves 16 open connections from one other address at a time; one more is answered 503 with Retry-After 10. Programs on this computer (127.0.0.1) aren't counted that way, but all connections together are at most 128, and more wait. Each waiting tx.wait or events.since wait= holds one, so reuse connections and don't start one waiter per order.

### A download button in my inscribed page does nothing in the arcade's Browser
The page runs in a sandbox with scripts and pointer lock only: downloads, popups and forms are off. Nothing in the page's own code, a blob: link or another content type changes that. Show the picture in the page instead; a right click may offer to save it, or the person opens the page outside the arcade.

### /chain/<key> answers 401 to my API key
API keys work only on /api/v1. POST /chain/<key> and /rpc take the cookie: Basic auth with the whole line in <home>/.cookie, read again after each start. There is no rpcuser or rpcpassword to set.

### gettxout answers null for an output that an explorer shows as unspent
By default it counts waiting transactions too: null means that one in the mempool already spends it. Pass false as the third parameter (include_mempool) to see the coin as the blocks have it, and don't pay out against it. On a borrowed chain it is the lender's word.

### "secret.key is missing or wrong for this database" after I copied arcade.mdbx
The wallet's words and the arcade's identity in arcade.mdbx are encrypted with the old folder's secret.key. Stop the arcade and copy that file beside the database too; a new one can't open it. Without it, restore the wallet from its 12 words in a fresh folder; imported keys aren't covered by the words.

### A long GET request is cut off with no answer at all
One request or header line may be at most 8 KiB; longer is closed. Send long values, such as a transaction's hex or a list of addresses, as POST with a JSON body. Without an API key or cookie a body may be at most 64 KiB.

### events.since returns nothing although things happened
Without a cursor it starts from now, so the first call is empty unless something happens while it waits (wait=): keep its `next` and pass it as cursor. cursor="0" starts at the oldest kept, wait= is at most 60 seconds, and limit at most 1000. The event `text` is a sentence for people, so confirm money facts with tx.status or tx.activity.

### My script can't tell "arcade not running" from "command refused" with the arcade command
The arcade command exits 2 when arcaded is not running and 1 for any other error. Point it at another data folder with --home DIR or ARCADE_HOME. For the chain write chain=doge after the command: --chain doge is left out when the command has no other argument, and then arcade wallet.coins --chain doge shows the default chain's coins.

### Every number I send is in satoshis. Can the command line take 1.5 PEP?
For wallet.send, borrow.send, mweb.send, psbt.send, a.tip and a few others the arcade command takes the coin with its ticker, such as arcade wallet.send to=@frog amount=1.5PEP chain=pep. The ticker must match the chain. Over /rpc and /api/v1 send whole smallest units.

### "the API answers only this computer" although my key is right
/api/v1 with an API key serves programs on the arcade's own computer only, and so do /rpc and /chain. A request from another machine, or one passed on by a proxy or tunnel that adds forwarding headers, gets 403. Have your website's server code run on that computer and call http://127.0.0.1:8420/api/v1/..., and don't forward the port to the internet.

### 413 "the body is too large for this request"
Without a known API key or the cookie a request body is at most 64 KiB, and a request that doesn't count as local may send none. Send your key as Authorization: Bearer ak_..., which raises the limit to 64 MiB. A mistyped or revoked key shows up as this error on a large body.

### My GET request says "client_ref must be 1 to 128 printable characters" or "tag required"
In a GET address a value made of digits becomes a number and true or false becomes a boolean, so an all-digit client_ref, tag or memo is no longer a string. Send a POST with a JSON body, where you choose the types: POST /api/v1/svc/pay {"to":"...","amount":1,"memo":"123","client_ref":"o-123"}. That call pays at once. Body fields win over query fields.

### Which error codes can my program branch on?
A failed /api/v1 call answers ok false with error and code, such as insufficient_funds, not_enough_arcade, not_found, bad_args, unknown_chain, not_installed, forbidden or starting. The code is worked out from the message's words and anything else is just error, so also keep the text. starting comes with HTTP 503 and retry_after_s; wait and ask again.

### How do I talk to the arcade from a local script without HTTP?
Open the Unix socket <arcade data folder>/arcaded.sock, write one JSON line such as {"cmd":"status"}, and read one line back with ok and result or error. No key is needed there and every command runs, sends included. Treat access to the socket as access to the wallet, and keep the data folder private.

### I lost my API key. Can I see it again?
No: the arcade keeps only its hash and shows the key once, when it is made. On this computer run apikey.list to find its id, apikey.revoke id=<id>, and apikey.create name=... perms=[...] for a new one. Revoke a key that has leaked in the same way, at once.

### Is a key with "wallet" and tip_limit 0 unable to spend anything?
No: tip_limit counts payments to an address, such as svc.pay, a.tip and feed tips, but not the fees and locked coin of what a "wallet" key writes, such as inscribe, ledger.repo_push or arc.blob_publish. Those have no daily limit. Give a program only the permissions it uses; a shop that only watches payments needs "read" at most.

### Is there a webhook when a payment arrives?
No, and events.since has no incoming-payment event to wait on. Poll tx.coins chain=... addresses=[...] or tx.activity chain=... addresses=[...] for your deposit addresses, at a gentle pace. events.since kinds=wallet,tag can narrow the log, which is mostly about this arcade's own actions.

### How do I find the URL, the cookie file and the list of commands?
Run rpc.info on the socket: it answers url for JSON-RPC, api for /api/v1/ and cookie_file. GET /api/v1/routes and /api/v1/openapi.json list every command with what it needs, without a key, from this computer. The port is 8420 by default and --http-port changes it.

### My waiting request is slow to return, or new ones hang
The web port serves at most 128 connections at once, this computer's included, and more wait. A tx.wait holds its connection up to 300 seconds, events.since up to 60 and chains.wait up to 600. Use short timeouts in a loop, and one poller for many orders.

## Chains: install, borrow, index, reorg, confirmations

### chains.add answered "queued": true and nothing is being installed
Only one chain installs at a time, and others wait their turn, smallest first. The answer's position, behind and blocked_by say where yours stands; chains.queue lists them and chains.queue_first key=... moves one to the front. Don't treat the answer as installed: poll chains.status key=... (headers-only light mode doesn't wait).

### tx.status says more confirmations than tx.coins or getrawtransaction
tx.status, tx.wait and explorer.tx count blocks: tip minus height plus one. tx.coins counts confirmations "for money", from the work or stake checked above the block, which can be lower or 0. For deposits on small or easy chains take the figure from tx.coins. getrawtransaction counts for money only where the chain is installed and up to date; on a borrowed or syncing chain it gives plain blocks, or a lender's word.

### getrawtransaction on a borrowed chain: what does "checked": false mean?
checked true means this arcade found the transaction in a block it checked itself; false means the confirmations are a lender's word, or it isn't in a block. from says which. Don't release goods on checked false. getrawtransaction verbose is needed to see these fields.

### My borrowed balance is too low for an address with very many coins
On a borrowed chain only 500 not-yet-checked coins are verified per call, largest first, and a lender names at most 5,000 per address. Ask again and more are counted. For a busy shop or payout wallet, install the chain.

### RPC error -28 "... is borrowed and has not started yet"
You called POST /chain/<key> right after borrowing was set up, before this arcade had a tip from a lender. Wait and retry; borrow.status shows each borrowed chain's lenders and tip. A chain that is neither kept nor borrowed gives 404 "is not kept or borrowed here" instead.

### chains.wait came back and my block isn't there
chains.wait also returns when the timeout runs out, with reached false and timed_out true; it is not an error. Call chains.wait chain=... height=... timeout=... (at most 600 seconds) again in a loop, and check reached. For N confirmations of a transaction at height h, wait for h+N-1 and then check the transaction again.

### How do I follow new blocks and notice a reorg?
Use explorer.blocks chain=... order=asc from=<height> and ask next from next_from. A height can be given a different block after a reorg, so keep each block's hash, re-read the last few heights, and undo what you credited when a hash changed. Re-check old payments with tx.status; don't assume a confirmed one stays confirmed.

### "... keeps no address index here, so its coins can't be found to send"
The chain is installed without the Addresses index, so balances and coins can't be read by address. Add it with chains.index_add key=<chain> index=addresses and wait for it to be built before sending. tx.coins needs the same index.

### status says sync "left_behind" for the ARCADE chain and nothing confirms
The network has moved on under rules this arcade's version doesn't have, so its copy is not the network's and nothing on it counts for money. Update the arcade, and check with status chain=arctest before you credit anything. Don't accept payments from this copy meanwhile.

### chains.add right after chains.remove: "blocks are still being deleted"
chains.remove deletes the chain's data, and the files are cleared in the background. Wait a minute and add it again. Remove is not a pause: use chains.pause and chains.resume if you only want it to stop for a while, because the data would have to be fetched again.

### I installed a chain with chains.add and the wallet says it keeps no address index
mode full keeps the blocks but adds no index by itself; ask for what you need in with, and as a JSON list: chains.add key=doge with=["addresses"]. A string such as "addresses" is silently ignored over JSON, so check chains.status afterwards. For a chain already installed use chains.index_add key=doge index=addresses; the home chain and ARCADE install their own way and don't read mode or with here.

### Which mode do I pick: full, chain, shared or light?
full keeps every block and takes the indexes you add, chain keeps every block with no index but Addresses, shared keeps a share of the data with other arcades, and light keeps headers only, with no blocks or indexes. index is listed but refused for now. A wallet or shop that reads its own coins needs the Addresses index, so light is not enough.

### What can status chain=... say in sync, and when is it safe to go on?
synced means within 2 blocks of the best height heard of, syncing means further behind, and unknown, waiting (borrowed with no lender yet), not_kept or left_behind mean don't rely on it. best_known and behind can be null, which is not 0. Require sync synced before you credit a payment, and then still count confirmations.

### What do "local", "borrowed" and "copy" mean in source?
local is this arcade's own copy, borrowed:<node> means a lending arcade's data that this one checks only in part, copy is an own copy still being imported, and none means the chain is not here. Log source with every balance or payment you record. For large amounts install the chain.

### How many confirmations should my shop wait for?
chains.list shows confirms {by, needs} per chain: needs is 1 on work chains and 6 on staked ones, and it is what a swap lock waits for, not a promise that a large payment is safe. Choose your own number by the amount and the chain, and read it from tx.coins, which counts confirmations for money. Recheck until you deliver.

### "payments on ... can't be confirmed here now: its lenders don't agree on its blocks"
A swap answers this before it puts anything on a borrowed chain whose newest blocks this arcade can't back yet; nothing was locked or ordered. Don't treat other payments on that chain as final meanwhile. Look at borrow.status for the lenders and the tip, then try again later, or install the chain for your own view.

### The tip went backwards after a crash. Is my indexer broken?
After a stop that didn't write the coin caches, the arcade winds the tip back at the next start and connects those blocks again; chains.status shows recovered_at_start {from, to}. Let your program accept a lower tip: keep block hashes with what you processed, and don't book a payment twice when the same block arrives again.

### RPC error -28 "is in an init install: not answered until it is built"
An init install stores blocks first and builds the chain's data in bulk afterwards, and until then /chain answers nothing for it, not even to borrowers. Poll chains.status key=... and wait. If your program can't wait, ask chains.add for init=false, a plain install, when you first add the chain.

### I already run a Core node. Do I have to download the chain again?
No: chains.add key=doge core_dir=<folder> reads your Core's folder once, with mode full or chain, and init=true can't be combined with it. chains.local_core key=doge instead takes blocks from a running Core as a peer, without an RPC password; it must keep every block, not pruned. Both need an admin key or this computer's socket.

### chains.add answers an installed status, not queued, for ARCADE, but waits for others
ARCADE's blocks come from other arcades, so it is installed at once, and a light install never waits either. Other chains queue while one is installing, smallest first. Branch on queued in the answer, and ask chains.status before you use the chain.

## Arcade Git, ARCADE blobs, svc.*, models

### svc.pay: is amount in satoshis like everywhere else?
No: svc.pay takes amount in whole ARCADE, so 2.5 means 2.5 ARCADE, and sending 250000000 would mean that many coins. The least is 0.01 and the memo at most 80 bytes. Use svc.pay to=<ARCADE address> amount=0.5 memo=<order> client_ref=<your id>, with no dry run: it pays at once.

### How does my service check that it was paid?
svc.paid txid=... memo=... answers in_block, paid (ARCADE, to this arcade's own address), paid_units and memo_found. Require in_block true, paid at least the price and memo_found true. memo_found only means that those letters are somewhere in the transaction, so a memo order1 is also found in order12: use long random memos of one length. It doesn't remember which txids you already used, so store them or one payment buys twice.

### arc.blob_publish without class: how long is my file kept?
Without class the blob is Permanent (0), the dearest class and one you can't take back. The numbers are 0 Permanent, 1 Release, 2 Temporary (90 days), 3 Boost. Pass class= as a number on every call (in JSON a word or a quoted "2" is read as 0), and run it without send=true first to see the fee.

### "long texts and files go on the ARCADE chain as blobs, and those need ARCADE installed here"
A borrowed ARCADE chain can't publish blobs. Install it in Chains & Coins first; one blob is at most 4 MB, and arc.blob_publish switches to a large blob in parts above that. The file path form works only on this computer's socket or cookie RPC; over an API key send hex.

### Can I keep a Temporary blob for good later?
Yes, while it still exists: arc.blob_upgrade id=<blob id> shows the difference to pay, and send=true pays it. An unknown, already Permanent or expired Temporary blob is refused. For a large file give the manifest's id, and every part is upgraded with it.

### "ledger.repo_push ... is at manifest ..., not the base this push was built on"
Someone pushed after you read the repository. Fetch, rebuild your push on the new manifest and push again; base is the manifest blob id you built on, or "" only for a new repository. Always pass base: without it the current manifest is taken, nothing is compared, and an old push quietly replaces what others pushed. force=true does the same on purpose, so don't script it.

### "@you can't push to @owner/name: fork it first"
Only the repository's owner and its maintainers can push. Fork it with ledger.repo_fork from=@owner/name name=..., push to your copy, and open a pull request with ledger.item_open. Only the owner can add you as a maintainer.

### My app's push is refused: "a push from an app is at most 3 MB at once"
An app page's push carries at most 3.8 million bytes of new files, although the message rounds it to 3. Push in smaller steps, or use git with the git-remote-arcade helper, which splits large packs.

### svc.ask: "no answer in time"
to is the arcade's node id (64 hex) or self, service is 1 to 32 of a-z, 0-9 and -, and timeout is in seconds, 600 by default and at most 1200. Whatever the timeout, 180 seconds without any part of an answer also ends it, so a slow service should send something in between. Without stream the answers may total 64 MiB; ask with stream over the socket for more. A timeout doesn't say the service did nothing, so don't repeat a request that costs money without checking.

### arcade.llm.image() in my app page always fails
Pictures aren't shared yet, so it rejects. arcade.llm.offers() and arcade.llm.chat({messages, max_tokens, ...}) work through the Models app; the player approves once per window, and chat answers content, usage, cost and left. Handle the rejection when the player says no or no seller is there.

### What does a blob cost, and how do I ask first?
Call arc.blob_publish hex=<bytes> type=<content type> class=0 without send=true: it answers blob_fee and fee in ARCADE's smallest units. From rules version 5 the blob fee per started 1,000 bytes is 0.003948 ARCADE for Permanent, 0.00282 Release, 0.000423 Temporary and 0.000282 Boost. class is a number (0 Permanent, 1 Release, 2 Temporary, 3 Boost); left out, or sent as a word, it silently means Permanent. The quote holds the signed transaction in hex, so keep it private.

### What does a git push to arcade:: cost, and can I dry-run it?
The git-remote-arcade helper publishes packs and a manifest as Permanent blobs with send=true, then pays for the push record; it asks no price and has no dry run. To estimate, take the size of the new objects and use the Permanent rate per started 1,000 bytes. Check what you are about to push before you run git push.

### I pushed a secret by mistake. Can I remove it with a force push?
No: a force push moves the repository's pointer, but the blobs already published are Permanent and public on ARCADE. Treat any key, password or recovery words in a push as leaked: move the coins and change the secret at once. Scan the commits before every push.

### My annotated tag arrives as a plain tag after pushing to arcade::
The helper records the commit that each pushed ref points at, so an annotated tag's own object, with its message and signature, is not kept. Publish release notes and signatures as files in the repository or as their own blob. Verify a clone by commit hash.

### Does pushing the same files again cost again?
A blob already in a block is not charged a second blob fee, except a Boost, and the answer marks it new: false; the transaction's own fee still applies. One still waiting for a block shows new: true and would be paid for again, so publish with a client_ref, and after an interrupted call ask tx.status client_ref=... before anything else. Sending the same bytes with another class doesn't change the class they have: a Temporary blob stays Temporary, and arc.blob_upgrade is what makes it Permanent.

### svc.pay answered fee 0.00001 where other sends give whole numbers
svc.pay's amount and fee are in whole ARCADE as decimals, while wallet.send, a.tip and the blob quotes use smallest units. Don't run both through one conversion. Give client_ref on each order, because svc.pay pays at once.

### "a helper for <service> is attached already"
One program at a time serves a service name on an arcade, so stop the old helper or choose another name of 1 to 32 characters of a-z, 0-9 and -. svc.attach works only on the arcade's Unix socket, and the connection then carries the requests. Over /rpc or the web API it is refused.

### How do I use svc.ask with my own arcade's service?
Give to=self, or a 64-hex node id for another arcade: svc.ask to=self service=<name> body={...} timeout=60. The answer has last and answers, at most 64 MiB in all unless you stream. It runs only over this computer's socket or cookie RPC.

### My app page called a push or issue, and nothing happened
An app page can't write a repository by itself: POST /r/repo/<op> files a request that the person approves in the arcade's window. Poll GET /r/repo/req/<id> and wait for repo.state done, and handle failed. Don't file the same request again while one waits.

### Can I publish a file bigger than 4 MB?
Yes, up to 100,000,000 bytes: arc.blob_publish_large sends parts of 4 MB over several blocks and then a manifest, whose id is the file's id. Run it without send=true for parts, fee and blocks, and watch arc.blob_publish_status. It resumes after a restart, and ARCADE must be installed here.
