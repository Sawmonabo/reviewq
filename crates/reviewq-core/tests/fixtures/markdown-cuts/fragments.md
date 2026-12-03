Intro text for the section.

***

After the rule.
%%%
- - -
A paragraph right after a rule.
%%%
# Top heading

Body under it.

### Third level ###

More body.
%%%
Setext title
============

Second setext
-------------

Body.
%%%
A paragraph
---
that became a heading above.
%%%
    indented code line one
    indented code line two

    after a blank line

Not code.
%%%
```rust
fn main() {
    println!("hi");
}
```

Text after.
%%%
~~~ info words here
tilde fence
~~~~
still inside
~~~

Outside.
%%%
   ```
   indented fence
  ```
After.
%%%
<pre>
kept   as written

with a blank line
</pre>

After pre.
%%%
<script>
let x = 1;

let y = 2;
</script>
After script.
%%%
<style>
p { color: red; }
</style>
After style.
%%%
<!-- a comment

that spans lines -->
After the comment.
%%%
<?php echo 1;

?>
After the instruction.
%%%
<!DOCTYPE html>
After the declaration.
%%%
<![CDATA[
raw

]]>
After CDATA.
%%%
<div>
*not emphasis inside the block*
</div>

*emphasis after*
%%%
<details>
<summary>Logs</summary>

```
log line
```

</details>

After the disclosure.
%%%
<custom-element>
text in it

more text
%%%
[ref]: https://example.com/ref "Title"

A paragraph using [ref] and [the link][ref].
%%%
[a]: /one
[b]: /two
[c]: /three

Links [a], [b] and [c].
%%%
A paragraph with *emphasis*, **strong**, `code`, [a link](https://example.com) and ~~strike~~.
Its second line continues it.
%%%
Line ending with two spaces  
and a hard break before this one.\
And a backslash break.
%%%
> A quote
> with two lines
>
> and a second paragraph.

Outside.
%%%
> Quote with a lazy
continuation line.

> Second quote.
%%%
> - a list in a quote
> - second item
>
>   item paragraph
%%%
- first item
- second item
  - nested item
    - deeper item
- third item
%%%
1. one
2. two
3. three

10. ten
    with its paragraph
%%%
-   wide item

      six-space line after a blank

-   next wide item
%%%
* star item
+ plus item
- dash item
%%%
1) paren one
2) paren two
%%%
- loose item

- another loose item

- third
%%%
- [ ] open task
- [x] done task
  - [ ] nested task
%%%
| Name | Size |
| :--- | ---: |
| alpha | 1 |
| beta | 22 |

After the table.
%%%
Name | Size
--- | ---
alpha | 1
beta | 2

After a leadless table.
%%%
Text with a note[^n1] and another[^n2].

[^n1]: The first note.
[^n2]: The second note
    with a second line.
%%%
Autolinks www.example.com and https://example.com/path plus a@example.com.
%%%
Entities &amp; &copy; &#35; and escapes \* \_ \[.
%%%
Images ![alt text](https://example.com/a.png) and ![](https://example.com/b.png).
%%%
Tabs	inside a line, and
	a tab-indented line.
%%%
para
# not lazy heading

para
2. not a list

para
1. a list
%%%
日本語の段落です。

- 項目
- 😀 emoji item

É accents ü naïve.
%%%
```mermaid
graph TD
  A --> B
```

After the diagram.
