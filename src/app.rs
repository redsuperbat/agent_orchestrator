use color_eyre::Result;
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers},
    style::Stylize,
    text::Line,
    widgets::{Block, Paragraph},
};

#[derive(Debug, Default)]
pub struct App {
    should_quit: bool,
}

impl App {
    /// Draws and handles events until the user quits.
    pub fn run(mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.should_quit {
            terminal.draw(|frame| self.render(frame))?;
            self.handle_event(&event::read()?);
        }
        Ok(())
    }

    fn render(&self, frame: &mut Frame) {
        let block = Block::bordered()
            .title(Line::from(" Agent Orchestrator ".bold()).centered())
            .title_bottom(Line::from(" q: quit ").centered());
        let body = Paragraph::new("Hello, ratatui!").centered().block(block);
        frame.render_widget(body, frame.area());
    }

    fn handle_event(&mut self, event: &Event) {
        if let Some(key) = event.as_key_press_event() {
            self.handle_key(key);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        match (key.modifiers, key.code) {
            (_, KeyCode::Char('q') | KeyCode::Esc)
            | (KeyModifiers::CONTROL, KeyCode::Char('c')) => self.should_quit = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn renders_title() {
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|frame| App::default().render(frame)).unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Agent Orchestrator"), "{screen}");
    }

    #[test]
    fn only_quit_keys_quit() {
        let mut app = App::default();
        app.handle_key(KeyCode::Char('x').into());
        assert!(!app.should_quit);
        app.handle_key(KeyCode::Char('q').into());
        assert!(app.should_quit);
    }
}
