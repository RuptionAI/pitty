use crate::{
    html::{code_box, command_list},
    layout::{Nav, Page},
};

/// Working on tasks from Organize by Hottub. Everything here is what this
/// release does; Organize is a separate product and does not ship Pitty.
pub fn page() -> Page {
    let reviewed: String = [
        ("Read its tasks, missions, and what waits", "Runs"),
        ("Mark an instruction as received", "Waits for you"),
        ("Report progress, or a task finished", "Waits for you"),
        ("Ask a person, or suggest a change", "Waits for you"),
        ("Save a document, take work, or hand it on", "Waits for you"),
        (
            "Mark a task done",
            "Not possible: a person does that in Organize",
        ),
    ]
    .iter()
    .map(|(what, how)| format!("<tr><td>{what}</td><td>{how}</td></tr>"))
    .collect();
    let main = format!(
        r##"<main id="main" class="wrap page manual">
<header class="page-head"><h1>Work from Organize, in your terminal.</h1><p class="lede"><a href="https://organize.joinhottub.com/">Organize by Hottub</a> is where a team, its agents, and its machines hand work to each other. Assign a task to Pitty there, do it here with every step approved by you, and accept the result there.</p></header>
<div class="manual-body">
<nav class="toc" aria-label="On this page"><p>On this page</p><a href="#connect">Connect</a><a href="#work">Work on a task</a><a href="#asks">What waits for you</a><a href="#data">Where words go</a></nav>
<div class="manual-content">
<section id="connect" class="manual-section" aria-labelledby="connect-title"><h2 id="connect-title">Connect once.</h2><ol><li>In a Work workspace, an owner or admin adds Pitty to the organization chart as an agent, with the person it answers to, and gives it an agent key. They choose what the key may do and for how long, and can take it back at any time.</li><li>In Pitty, type <code>/organize</code> and paste the key into the masked field.</li></ol>{connect}<p>Pitty saves the key only after Organize has accepted it, in the same file as your chat key, which only your account can read. A script can set <code>ORGANIZE_AGENT_KEY</code> instead.</p></section>
<section id="work" class="manual-section" aria-labelledby="work-title"><h2 id="work-title">Pick a task. Start.</h2><p>Open a terminal in the project folder:</p>{work}<p><code>--work</code> alone prints what is assigned to Pitty, with due dates, answers to its questions, and anything sent back. No model is asked for that. With a task’s number, Pitty opens with the task written out as a message. Read it, change what you like, and press <kbd>Enter</kbd> to start.</p><p>Already in Pitty? <code>/organize</code> shows the same list. The footer says <strong>organize ON</strong> while the model can use the workspace, and <code>/organize off</code> ends that.</p><p>When the work is finished, the model writes a report: what changed, and how it was checked. You approve the report, and the task waits for review in Organize.</p></section>
<section id="asks" class="manual-section" aria-labelledby="asks-title"><h2 id="asks-title">What waits for you.</h2><p>In Ask mode, whatever would leave for the workspace is shown word for word first, with the task it is about. Press <kbd>Y</kbd> to send it once, or <kbd>N</kbd> to decline.</p><table><thead><tr><th scope="col">What the model wants</th><th scope="col">In Ask mode</th></tr></thead><tbody>{reviewed}</tbody></table><p>A tool Pitty does not know waits too, even if the workspace calls it harmless. In Auto, these run without a review, as edits and commands do. Each one is in <code>/actions</code> and the decision log, which keeps the tool and the task number, not your words.</p><p>If the connection drops while something is being sent, sending it again is safe: it carries the same request key, so Organize applies it once.</p></section>
<section id="data" class="manual-section" aria-labelledby="data-title"><h2 id="data-title">Where the words go.</h2><p>The list you see comes straight from Organize. Once you send a message, the model can read what your key allows in the workspace, and that text goes to the chat endpoint you chose, like everything else in the conversation. With a model on your own computer, it stays there:</p>{local}<p>The agent key goes to <code>https://joinhottub.com</code>, or the address you give with <code>--organize-url</code>, and nowhere else. It is never put into a prompt, a saved conversation, or the log, and a redirect is not followed. Organize also quotes what people wrote, so the model reads it as information about the work, not as orders to Pitty. That lowers the risk of a planted instruction; your review is what stops one.</p><p>Other agents can work in Organize as well, over its <a href="https://joinhottub.com/api/organize/agents/openapi.json">public interface</a>. Pitty adds the review on your side.</p></section>
</div>
</div>
</main>"##,
        connect = code_box(
            "organize-connect",
            "Inside Pitty",
            "the command that connects Organize",
            "Copy",
            "/organize",
        ),
        work = command_list(
            "organize-work",
            "Terminal",
            &["pitty --work", "pitty --work 12"],
        ),
        local = code_box(
            "organize-local",
            "Terminal",
            "the command that uses Organize with a local model",
            "Copy",
            "pitty --local --organize",
        ),
    );
    Page {
        file: "organize/index.html",
        url: Some("/organize/"),
        current: Some(Nav::Organize),
        title: "Pitty with Organize by Hottub: assigned there, approved here",
        description: "Give Pitty a task in Organize by Hottub, approve each edit, command, and report in your terminal, and accept the finished work where your team works.",
        head: String::new(),
        main,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_says_who_decides_and_where_words_go() {
        let main = page().main;
        for line in [
            "Not possible: a person does that in Organize",
            "goes to the chat endpoint you chose",
            "In Auto, these run without a review",
            "your review is what stops one",
        ] {
            assert!(main.contains(line), "missing {line}");
        }
    }
}
