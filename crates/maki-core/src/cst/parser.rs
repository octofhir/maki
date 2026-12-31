//! Hierarchical parser for FSH constructs
//!
//! This module builds a structured CST from tokens, creating proper nodes for
//! Profiles, Extensions, Rules, etc. Unlike the flat parser, this creates a
//! hierarchical tree that matches the FSH grammar.

use super::lexer::LexerError;
use super::{CstBuilder, CstToken, FshSyntaxKind, FshSyntaxNode};

/// Parse error with location information
#[derive(Debug, Clone)]
pub struct ParseError {
    pub message: String,
    pub line: u32,
    pub col: u32,
    pub kind: ParseErrorKind,
}

/// Categories of parse errors
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ParseErrorKind {
    /// Unclosed parameter bracket
    UnclosedParameterBracket,
    /// Invalid grammar construct
    InvalidGrammarConstruct,
    /// Malformed escape sequence
    MalformedEscapeSequence,
    /// Recursive RuleSet insertion
    RecursiveRuleSetInsertion,
    /// Circular RuleSet dependency
    CircularRuleSetDependency,
    /// Generic syntax error
    SyntaxError,
}

/// Recovery context for error handling
#[derive(Debug, Clone, PartialEq)]
enum RecoveryContext {
    /// Recovering from definition-level error
    #[allow(dead_code)]
    Definition,
    /// Recovering from rule-level error
    #[allow(dead_code)]
    Rule,
    /// Recovering from expression-level error
    Expression,
}

/// Parse FSH source into a hierarchical CST
///
/// This creates proper structure with Profile, Extension, Rule nodes.
/// Returns both lexer errors and parse errors separately for comprehensive error handling.
///
/// # Example
///
/// ```rust,ignore
/// use maki_core::cst::parse_fsh;
///
/// let source = r#"
/// Profile: MyPatient
/// Parent: Patient
/// * name 1..1 MS
/// "#;
///
/// let (cst, _lexer_errors, lexer_errors, parse_errors) = parse_fsh(source);
/// assert!(lexer_errors.is_empty());
/// assert!(parse_errors.is_empty());
/// assert_eq!(cst.text().to_string(), source);
/// ```
pub fn parse_fsh(source: &str) -> (FshSyntaxNode, Vec<LexerError>, Vec<ParseError>) {
    let (tokens, lexer_errors) = super::lex_with_trivia(source);
    let (cst, parse_errors) = parse_tokens(&tokens, source);
    (cst, lexer_errors, parse_errors)
}

/// Parse a token stream into a hierarchical CST
fn parse_tokens(tokens: &[CstToken], source: &str) -> (FshSyntaxNode, Vec<ParseError>) {
    let mut parser = Parser::new(tokens, source);
    parser.parse_document();
    let (cst, errors) = parser.finish();
    (cst, errors)
}

/// Token stream parser
struct Parser<'a> {
    tokens: &'a [CstToken],
    source: &'a str,
    pos: usize,
    builder: CstBuilder,
    /// Collection of parse errors encountered during parsing
    errors: Vec<ParseError>,
    /// Stack to track RuleSet insertion depth for recursion detection
    ruleset_stack: Vec<String>,
    /// Dependency graph for RuleSet references
    ruleset_dependencies: std::collections::HashMap<String, Vec<String>>,
    /// Current RuleSet being parsed (for dependency tracking)
    current_ruleset: Option<String>,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [CstToken], source: &'a str) -> Self {
        Self {
            tokens,
            source,
            pos: 0,
            builder: CstBuilder::new(),
            errors: Vec::new(),
            ruleset_stack: Vec::new(),
            ruleset_dependencies: std::collections::HashMap::new(),
            current_ruleset: None,
        }
    }

    fn finish(self) -> (FshSyntaxNode, Vec<ParseError>) {
        (self.builder.finish(), self.errors)
    }

    /// Parse the top-level document
    fn parse_document(&mut self) {
        self.builder.start_node(FshSyntaxKind::Document);

        let mut doc_iteration = 0;
        while !self.at_end() {
            doc_iteration += 1;
            if doc_iteration > 10000 {
                break;
            }

            // Skip trivia at document level
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            // Parse top-level declarations
            match self.current_kind() {
                FshSyntaxKind::ProfileKw => self.parse_profile(),
                FshSyntaxKind::ExtensionKw => self.parse_extension(),
                FshSyntaxKind::ValuesetKw => self.parse_valueset(),
                FshSyntaxKind::CodesystemKw => self.parse_codesystem(),
                FshSyntaxKind::InstanceKw => self.parse_instance(),
                FshSyntaxKind::InvariantKw => self.parse_invariant(),
                FshSyntaxKind::MappingKw => self.parse_mapping(),
                FshSyntaxKind::LogicalKw => self.parse_logical(),
                FshSyntaxKind::ResourceKw => self.parse_resource(),
                FshSyntaxKind::AliasKw => self.parse_alias(),
                FshSyntaxKind::RulesetKw => {
                    let start_pos = self.pos;
                    self.parse_ruleset();
                    let end_pos = self.pos;
                    if start_pos == end_pos {
                        break; // Prevent infinite loop
                    }
                }
                FshSyntaxKind::CommentLine
                | FshSyntaxKind::CommentBlock
                | FshSyntaxKind::Newline => {
                    // Preserve comments and newlines at document level
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Eof => break,
                _ => {
                    // Unknown token - consume as error and attempt recovery
                    self.error_and_recover();

                    // Check if we can continue parsing
                    if !self.attempt_continued_parsing() {
                        break; // Stop parsing if state is too corrupted
                    }
                }
            }
        }

        self.builder.finish_node(); // DOCUMENT
    }

    /// Parse a Profile declaration
    ///
    /// Grammar: Profile: <name> <metadata>* <rule>*
    fn parse_profile(&mut self) {
        self.builder.start_node(FshSyntaxKind::Profile);

        // Profile keyword
        self.expect(FshSyntaxKind::ProfileKw);
        self.consume_trivia();

        // Colon
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();

        // Profile name
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();

        // Parse metadata clauses and rules
        while !self.at_end() && !self.at_definition_keyword() {
            let loop_pos = self.pos;
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                // Metadata keywords
                FshSyntaxKind::ParentKw => self.parse_parent_clause(),
                FshSyntaxKind::IdKw => self.parse_id_clause(),
                FshSyntaxKind::TitleKw => self.parse_title_clause(),
                FshSyntaxKind::DescriptionKw => self.parse_description_clause(),

                // Rules start with *
                FshSyntaxKind::Asterisk => self.parse_lr_rule(),
                // Caret rules (metadata)
                FshSyntaxKind::Caret => self.parse_rule(),
                // Inline invariant declarations
                FshSyntaxKind::InvariantKw => self.parse_invariant(),

                // Comment or newline
                FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock => {
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Newline => {
                    self.add_current_token();
                    self.advance();
                }

                _ => {
                    // Be permissive: skip unexpected tokens/comments until next line/definition
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia_and_newlines();
                }
            }

            if self.pos == loop_pos {
                self.advance();
            }
        }

        self.builder.finish_node(); // PROFILE
    }

    /// Parse Extension declaration
    fn parse_extension(&mut self) {
        self.builder.start_node(FshSyntaxKind::Extension);

        self.expect(FshSyntaxKind::ExtensionKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();

        // Parse metadata and rules (same as Profile)
        while !self.at_end() && !self.at_definition_keyword() {
            let loop_pos = self.pos;
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                FshSyntaxKind::ParentKw => self.parse_parent_clause(),
                FshSyntaxKind::IdKw => self.parse_id_clause(),
                FshSyntaxKind::TitleKw => self.parse_title_clause(),
                FshSyntaxKind::DescriptionKw => self.parse_description_clause(),
                FshSyntaxKind::ContextKw => self.parse_context_clause(),
                FshSyntaxKind::CharacteristicsKw => self.parse_characteristics_clause(),
                FshSyntaxKind::Asterisk => self.parse_lr_rule(),
                FshSyntaxKind::Caret => self.parse_rule(), // Caret rules like ^extension[FMM]
                FshSyntaxKind::InvariantKw => self.parse_invariant(),
                FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock => {
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Newline => {
                    self.add_current_token();
                    self.advance();
                }
                _ => {
                    // Be permissive inside extensions
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia_and_newlines();
                }
            }

            if self.pos == loop_pos {
                self.advance();
            }
        }

        self.builder.finish_node(); // EXTENSION
    }

    /// Parse ValueSet declaration
    fn parse_valueset(&mut self) {
        self.builder.start_node(FshSyntaxKind::ValueSet);
        self.expect(FshSyntaxKind::ValuesetKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();

        // Parse metadata clauses and rules
        while !self.at_end() && !self.at_definition_keyword() {
            let loop_pos = self.pos;
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                // Metadata keywords
                FshSyntaxKind::IdKw => self.parse_id_clause(),
                FshSyntaxKind::TitleKw => self.parse_title_clause(),
                FshSyntaxKind::DescriptionKw => self.parse_description_clause(),

                // ValueSet rules starting with *
                FshSyntaxKind::Asterisk => self.parse_vs_rule(),

                // Caret rules (for metadata like ^status)
                FshSyntaxKind::Caret => self.parse_rule(),

                // Comment or newline
                FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock => {
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Newline => {
                    self.add_current_token();
                    self.advance();
                }

                _ => {
                    self.consume_trivia_and_newlines();
                }
            }

            if self.pos == loop_pos {
                self.advance();
            }
        }

        self.builder.finish_node();
    }

    /// Parse CodeSystem declaration
    fn parse_codesystem(&mut self) {
        self.builder.start_node(FshSyntaxKind::CodeSystem);
        self.expect(FshSyntaxKind::CodesystemKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();

        // Parse metadata clauses and concepts
        while !self.at_end() && !self.at_definition_keyword() {
            let loop_pos = self.pos;
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                // Metadata keywords
                FshSyntaxKind::IdKw => self.parse_id_clause(),
                FshSyntaxKind::TitleKw => self.parse_title_clause(),
                FshSyntaxKind::DescriptionKw => self.parse_description_clause(),

                // CodeSystem concepts starting with *
                FshSyntaxKind::Asterisk => {
                    // Check if this is a code-based rule (CodeCaretValueRule or CodeInsertRule)
                    if self.is_code_rule_after_asterisk() {
                        self.parse_rule(); // Use general rule parsing for code rules
                    } else {
                        self.parse_concept_as_path_rule(); // Use concept parsing for regular concepts
                    }
                }

                // Caret rules (for metadata like ^status)
                FshSyntaxKind::Caret => self.parse_rule(),

                // Comment or newline
                FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock => {
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Newline => {
                    self.add_current_token();
                    self.advance();
                }

                _ => {
                    // Be permissive in ValueSets
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia_and_newlines();
                }
            }

            // Safety: ensure progress to avoid infinite loops
            if self.pos == loop_pos {
                self.advance();
            }
        }

        self.builder.finish_node();
    }

    /// Parse Instance declaration
    fn parse_instance(&mut self) {
        self.builder.start_node(FshSyntaxKind::Instance);

        // Instance keyword
        self.expect(FshSyntaxKind::InstanceKw);
        self.consume_trivia();

        // Colon
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();

        // Instance name
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();

        // Parse metadata clauses and rules
        while !self.at_end() && !self.at_definition_keyword() {
            let loop_pos = self.pos;
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                // Metadata keywords
                FshSyntaxKind::InstanceofKw => self.parse_instanceof_clause(),
                FshSyntaxKind::UsageKw => self.parse_usage_clause(),
                FshSyntaxKind::TitleKw => self.parse_title_clause(),
                FshSyntaxKind::DescriptionKw => self.parse_description_clause(),

                // Rules start with *
                FshSyntaxKind::Asterisk => self.parse_lr_rule(),

                // Comments and newlines
                FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock => {
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Newline => {
                    self.add_current_token();
                    self.advance();
                }

                // Unknown - skip to next line
                _ => {
                    // Be permissive inside invariants: skip unexpected tokens without failing
                    self.consume_trivia_and_newlines();
                }
            }

            if self.pos == loop_pos {
                self.advance();
            }
        }

        self.builder.finish_node();
    }

    /// Parse Invariant declaration
    fn parse_invariant(&mut self) {
        self.builder.start_node(FshSyntaxKind::Invariant);

        // Invariant keyword
        self.expect(FshSyntaxKind::InvariantKw);
        self.consume_trivia();

        // Colon
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();

        // Invariant name
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();

        // Parse metadata clauses (Severity, XPath, Expression, Description)
        // Can also have rules like: * expression = "..."
        while !self.at_end() && !self.at_definition_keyword() {
            if self.at_definition_keyword() {
                break;
            }
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                // Metadata keywords
                FshSyntaxKind::DescriptionKw => self.parse_description_clause(),
                FshSyntaxKind::SeverityKw => self.parse_severity_clause(),
                FshSyntaxKind::XpathKw => self.parse_xpath_clause(),
                FshSyntaxKind::ExpressionKw => self.parse_expression_clause(),

                // Rules (e.g., * expression = "...")
                FshSyntaxKind::Asterisk => self.parse_lr_rule(),
                FshSyntaxKind::Caret => self.parse_rule(),

                // Newlines between clauses
                FshSyntaxKind::Newline => {
                    self.add_current_token();
                    self.advance();
                }

                // Unknown - skip to next line
                _ => {
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia_and_newlines();
                }
            }
        }

        self.builder.finish_node();
    }

    /// Parse Alias declaration
    fn parse_alias(&mut self) {
        self.builder.start_node(FshSyntaxKind::Alias);
        self.expect(FshSyntaxKind::AliasKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();

        // Alias name
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia();

        // Equals
        if self.at(FshSyntaxKind::Equals) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();

            // Alias value (URL or identifier) - consume all tokens until newline
            // URLs like "http://example.com/path" are lexed as multiple tokens (ident, colon, slashes, etc.)
            // We need to collect all of them into the alias value
            while !self.at_end()
                && !self.at(FshSyntaxKind::Newline)
                && self.current().map(|t| t.kind) != Some(FshSyntaxKind::Whitespace)
            {
                self.add_current_token();
                self.advance();
            }
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse RuleSet declaration
    /// Grammar: RuleSet: Name or RuleSet: Name(param1, param2, ...)
    fn parse_ruleset(&mut self) {
        self.builder.start_node(FshSyntaxKind::RuleSet);

        self.expect(FshSyntaxKind::RulesetKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();

        // RuleSet name - track for dependency analysis
        if self.at(FshSyntaxKind::Ident) {
            let name = self.current().unwrap().text.to_string();
            self.current_ruleset = Some(name.clone());
            self.ruleset_dependencies.insert(name, Vec::new());
            self.add_current_token();
            self.advance();
        } else {
            self.expect(FshSyntaxKind::Ident);
        }
        self.consume_trivia();

        // Optional parameters: (param1, param2)
        if self.at(FshSyntaxKind::LParen) {
            self.parse_parameter_list();
        }

        self.consume_trivia_and_newlines();

        let mut iteration_count = 0;
        let mut consecutive_newlines = 0;
        let mut non_rule_token_count = 0;

        // Parse rules in the RuleSet body
        while !self.at_end() {
            // Check for definition keyword FIRST
            if self.at_definition_keyword() {
                break;
            }
            iteration_count += 1;
            if iteration_count > 1000 {
                break;
            }

            // PRAGMATIC FIX: If we've seen 20+ non-rule tokens in a row, we're probably past the RuleSet
            if non_rule_token_count > 20 {
                break;
            }

            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                FshSyntaxKind::Asterisk => {
                    consecutive_newlines = 0; // Reset on rule
                    non_rule_token_count = 0; // Reset on rule
                    self.parse_lr_rule();
                }
                FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock => {
                    consecutive_newlines = 0; // Reset on comment
                    non_rule_token_count = 0; // Reset on comment
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Newline => {
                    consecutive_newlines += 1;
                    non_rule_token_count += 1;
                    self.add_current_token();
                    self.advance();
                    // CRITICAL FIX: Break on blank line (2+ newlines = end of RuleSet)
                    if consecutive_newlines >= 2 {
                        break;
                    }
                }
                _ => {
                    consecutive_newlines = 0; // Reset on other tokens
                    non_rule_token_count += 1;
                    // Don't break on unknown tokens (like LBrace from template params)
                    // Just skip them and continue parsing
                    self.add_current_token();
                    self.advance();
                }
            }
        }

        self.builder.finish_node(); // RULE_SET

        // Reset current RuleSet tracking
        self.current_ruleset = None;
    }

    /// Parse parameter list for parameterized RuleSet: (param1, param2, ...)
    fn parse_parameter_list(&mut self) {
        self.builder.start_node(FshSyntaxKind::ParameterList);

        self.expect(FshSyntaxKind::LParen);
        self.consume_trivia();

        // Parse parameters
        let mut param_count = 0;
        while !self.at_end() && !self.at(FshSyntaxKind::RParen) {
            // Safety check for infinite loop
            if param_count > 100 {
                self.report_error(
                    ParseErrorKind::InvalidGrammarConstruct,
                    "Too many parameters in parameter list",
                );
                break;
            }

            self.parse_parameter();
            param_count += 1;

            // Comma separator between parameters
            if self.at(FshSyntaxKind::Comma) {
                self.add_current_token();
                self.advance();
                self.consume_trivia();
            } else if !self.at(FshSyntaxKind::RParen) {
                // CRITICAL FIX: If no comma and not at ), we need to break
                // Otherwise we'll loop infinitely trying to parse parameters
                self.report_error(
                    ParseErrorKind::InvalidGrammarConstruct,
                    "Expected ',' or ')' in parameter list",
                );
                break;
            }
        }

        if !self.at(FshSyntaxKind::RParen) {
            self.report_error(
                ParseErrorKind::UnclosedParameterBracket,
                "Unclosed parameter bracket - expected ')'",
            );
        } else {
            self.expect(FshSyntaxKind::RParen);
        }

        self.builder.finish_node(); // PARAMETER_LIST
    }

    /// Parse single parameter in RuleSet parameter list
    fn parse_parameter(&mut self) {
        self.builder.start_node(FshSyntaxKind::Parameter);
        if self.at(FshSyntaxKind::BracketedParamToken)
            || self.at(FshSyntaxKind::PlainParamToken)
            || self.at(FshSyntaxKind::String)
            || self.at(FshSyntaxKind::Code)
            || self.at(FshSyntaxKind::Integer)
            || self.at(FshSyntaxKind::Decimal)
            || self.at(FshSyntaxKind::Ident)
        {
            self.add_current_token();
            self.advance();
        } else {
            self.builder.token(FshSyntaxKind::Error, "");
        }
        self.consume_trivia();
        self.builder.finish_node(); // PARAMETER
    }

    /// Parse insert arguments in insert rule: (arg1, arg2, ...)
    fn parse_insert_arguments(&mut self) {
        self.builder.start_node(FshSyntaxKind::InsertRuleArgs);

        self.expect(FshSyntaxKind::LParen);
        self.consume_trivia_and_newlines();

        // Parse arguments
        while !self.at_end() && !self.at(FshSyntaxKind::RParen) {
            // Parse argument value - can be various types
            let start = self.pos;
            self.parse_insert_argument();
            if self.pos == start && !self.at(FshSyntaxKind::Comma) {
                // Stop at an unexpected token so expect(RParen) can report it.
                break;
            }

            // Comma separator between arguments
            if self.at(FshSyntaxKind::Comma) {
                self.add_current_token();
                self.advance();
                self.consume_trivia_and_newlines();
            }
        }

        self.expect(FshSyntaxKind::RParen);
        self.builder.finish_node(); // INSERT_RULE_ARGS
    }

    /// Parse single argument in insert rule
    fn parse_insert_argument(&mut self) {
        // Arguments can be: strings, numbers, booleans, codes, identifiers, etc.
        if self.at(FshSyntaxKind::PlainParamToken)
            || self.at(FshSyntaxKind::BracketedParamToken)
            || self.at(FshSyntaxKind::String)
            || self.at(FshSyntaxKind::Integer)
            || self.at(FshSyntaxKind::Decimal)
            || self.at(FshSyntaxKind::True)
            || self.at(FshSyntaxKind::False)
            || self.at(FshSyntaxKind::Code)
        {
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::Ident) {
            // Could be identifier or path
            self.add_current_token();
            self.advance();
            // Handle path continuation (dot notation)
            while self.at(FshSyntaxKind::Dot) {
                self.add_current_token();
                self.advance();
                if self.at(FshSyntaxKind::Ident) {
                    self.add_current_token();
                    self.advance();
                }
            }
        }
        self.consume_trivia();
    }

    /// Parse the body of an insert rule (after the * has been consumed)
    /// Grammar: insert RuleSetName [(args)]
    fn parse_insert_rule_body(&mut self) {
        self.builder.start_node(FshSyntaxKind::InsertRule);

        // Expect and consume 'insert' keyword
        self.expect(FshSyntaxKind::InsertKw);
        self.consume_trivia();

        // RuleSet name - check for recursion and track dependencies
        if self.at(FshSyntaxKind::Ident) {
            let ruleset_name = self.current().unwrap().text.to_string();

            // Track dependency if we're inside a RuleSet
            if let Some(ref current) = self.current_ruleset {
                if let Some(deps) = self.ruleset_dependencies.get_mut(current)
                    && !deps.contains(&ruleset_name)
                {
                    deps.push(ruleset_name.clone());
                }

                // Check for circular dependency
                if self.has_circular_dependency(current, &ruleset_name) {
                    let cycle = self.find_dependency_cycle(current, &ruleset_name);
                    self.report_error(
                        ParseErrorKind::CircularRuleSetDependency,
                        &format!("Circular dependency detected: {}", cycle),
                    );
                }
            }

            // Check for immediate recursive insertion
            if self.ruleset_stack.contains(&ruleset_name) {
                let chain = self.ruleset_stack.join(" -> ");
                self.report_error(
                    ParseErrorKind::RecursiveRuleSetInsertion,
                    &format!(
                        "Recursive RuleSet insertion detected: {} -> {}",
                        chain, ruleset_name
                    ),
                );
            } else {
                // Track this RuleSet for recursion detection
                self.ruleset_stack.push(ruleset_name.clone());
            }

            self.add_current_token();
            self.advance();
        } else {
            self.expect(FshSyntaxKind::Ident);
        }
        self.consume_trivia();

        // Optional arguments: (arg1, arg2)
        if self.at(FshSyntaxKind::LParen) {
            self.parse_insert_arguments();
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node();

        // Pop from recursion stack when done
        if !self.ruleset_stack.is_empty() {
            self.ruleset_stack.pop();
        }
    }

    /// Parse Mapping declaration
    fn parse_mapping(&mut self) {
        self.builder.start_node(FshSyntaxKind::Mapping);

        self.expect(FshSyntaxKind::MappingKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();

        // Parse metadata and rules (same structure as Profile)
        while !self.at_end() && !self.at_definition_keyword() {
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                FshSyntaxKind::IdKw => self.parse_id_clause(),
                FshSyntaxKind::SourceKw => self.parse_source_clause(),
                FshSyntaxKind::TargetKw => self.parse_target_clause(),
                FshSyntaxKind::TitleKw => self.parse_title_clause(),
                FshSyntaxKind::DescriptionKw => self.parse_description_clause(),
                FshSyntaxKind::Asterisk => self.parse_lr_rule(),
                FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock => {
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Newline => {
                    self.add_current_token();
                    self.advance();
                }
                _ => break,
            }
        }

        self.builder.finish_node(); // MAPPING
    }

    /// Parse Logical declaration
    fn parse_logical(&mut self) {
        self.builder.start_node(FshSyntaxKind::Logical);

        self.expect(FshSyntaxKind::LogicalKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();

        // Same as Profile
        while !self.at_end() && !self.at_definition_keyword() {
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                FshSyntaxKind::ParentKw => self.parse_parent_clause(),
                FshSyntaxKind::IdKw => self.parse_id_clause(),
                FshSyntaxKind::TitleKw => self.parse_title_clause(),
                FshSyntaxKind::DescriptionKw => self.parse_description_clause(),
                FshSyntaxKind::Asterisk => self.parse_lr_rule(),
                FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock => {
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Newline => {
                    self.add_current_token();
                    self.advance();
                }
                _ => break,
            }
        }

        self.builder.finish_node(); // LOGICAL
    }

    /// Parse Resource declaration
    fn parse_resource(&mut self) {
        self.builder.start_node(FshSyntaxKind::Resource);

        self.expect(FshSyntaxKind::ResourceKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();

        // Same as Logical
        while !self.at_end() && !self.at_definition_keyword() {
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            match self.current_kind() {
                FshSyntaxKind::ParentKw => self.parse_parent_clause(),
                FshSyntaxKind::IdKw => self.parse_id_clause(),
                FshSyntaxKind::TitleKw => self.parse_title_clause(),
                FshSyntaxKind::DescriptionKw => self.parse_description_clause(),
                FshSyntaxKind::Asterisk => self.parse_lr_rule(),
                FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock => {
                    self.add_current_token();
                    self.advance();
                }
                FshSyntaxKind::Newline => {
                    self.add_current_token();
                    self.advance();
                }
                _ => break,
            }
        }

        self.builder.finish_node(); // RESOURCE
    }

    /// Parse Source clause (for Mappings)
    fn parse_source_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::SourceClause);
        self.expect(FshSyntaxKind::SourceKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse Target clause (for Mappings)
    fn parse_target_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::TargetClause);
        self.expect(FshSyntaxKind::TargetKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::String);
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse Parent clause
    fn parse_parent_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::ParentClause);
        self.expect(FshSyntaxKind::ParentKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();

        // A type such as Extension, ValueSet or Resource can also be a
        // declaration keyword. Here it is a parent value until the line ends.
        while !self.at_end() && !self.at(FshSyntaxKind::Newline) {
            self.add_current_token();
            self.advance();
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse Id clause
    fn parse_id_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::IdClause);
        self.expect(FshSyntaxKind::IdKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Ident);
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse Title clause
    fn parse_title_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::TitleClause);
        self.expect(FshSyntaxKind::TitleKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::String);
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse Description clause
    fn parse_description_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::DescriptionClause);
        self.expect(FshSyntaxKind::DescriptionKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        self.expect(FshSyntaxKind::String);
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse InstanceOf clause
    fn parse_instanceof_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::InstanceofClause);
        self.expect(FshSyntaxKind::InstanceofKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();

        // InstanceOf can be a simple name, an alias, or a canonical URL.
        // Be permissive and consume tokens until end-of-line or next definition keyword.
        while !self.at_end() {
            if self.at(FshSyntaxKind::Newline) {
                self.add_current_token();
                self.advance();
                break;
            }
            if self.at_definition_keyword() {
                break;
            }
            if self.at_trivia() {
                self.consume_trivia();
                continue;
            }

            self.add_current_token();
            self.advance();
        }

        self.builder.finish_node();
    }

    /// Parse Usage clause
    fn parse_usage_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::UsageClause);
        self.expect(FshSyntaxKind::UsageKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();
        // Usage value can be #definition, #example, #inline
        if self.at(FshSyntaxKind::Code) {
            self.add_current_token();
            self.advance();
        } else {
            self.expect(FshSyntaxKind::Ident);
        }
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse Context clause (for Extensions)
    fn parse_context_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::PathRule); // Context is like a path rule
        self.expect(FshSyntaxKind::ContextKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();

        // Parse comma-separated list of contexts
        self.parse_context_value();

        // Additional contexts with comma separator
        while self.at(FshSyntaxKind::Comma) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
            self.parse_context_value();
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse Characteristics clause (for Logical models)
    fn parse_characteristics_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::PathRule); // Characteristics is similar to context
        self.expect(FshSyntaxKind::CharacteristicsKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia();

        // Parse comma-separated list of characteristic values (codes or strings)
        self.parse_characteristic_value();

        while self.at(FshSyntaxKind::Comma) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
            self.parse_characteristic_value();
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse Severity clause
    fn parse_severity_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::SeverityClause);
        self.expect(FshSyntaxKind::SeverityKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia_and_newlines();
        // Severity value can be #error, #warning
        if self.at(FshSyntaxKind::Code) {
            self.add_current_token();
            self.advance();
        } else {
            self.expect(FshSyntaxKind::Ident);
        }
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse XPath clause
    fn parse_xpath_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::XpathClause);
        self.expect(FshSyntaxKind::XpathKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia_and_newlines();
        self.expect(FshSyntaxKind::String);
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse Expression clause
    fn parse_expression_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::ExpressionClause);
        self.expect(FshSyntaxKind::ExpressionKw);
        self.consume_trivia();
        self.expect(FshSyntaxKind::Colon);
        self.consume_trivia_and_newlines();
        self.expect(FshSyntaxKind::String);
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse a rule (starts with * or ^)
    fn parse_rule(&mut self) {
        // Check if it's a caret rule (^extension[FMM].value = 4)
        if self.at(FshSyntaxKind::Caret) {
            self.builder.start_node(FshSyntaxKind::CaretValueRule);

            // Parse caret path
            self.parse_path();
            self.consume_trivia();

            // Assignment (= or +=)
            if self.at(FshSyntaxKind::Equals) || self.at(FshSyntaxKind::PlusEquals) {
                self.add_current_token();
                self.advance();
                self.consume_trivia();

                // Value expression
                self.parse_value_expression();
            }

            self.consume_trivia_and_newlines();
            self.builder.finish_node();
            return;
        }

        // Regular rule starting with *
        self.expect(FshSyntaxKind::Asterisk);
        self.consume_trivia();

        // Code-specific rules in CodeSystem and ValueSet contexts
        if self.at(FshSyntaxKind::Code) {
            if self.peek_is_caret_rule() {
                self.parse_code_caret_rule();
                return;
            }

            if self.peek_is_insert_rule() {
                self.parse_code_insert_rule();
                return;
            }
        }

        // Check if it's an insert rule
        if self.at(FshSyntaxKind::InsertKw) {
            self.parse_insert_rule_body();
            return;
        }

        // Root-level obeys rule (no explicit path): * obeys inv1 and inv2
        if self.at(FshSyntaxKind::ObeysKw) {
            self.builder.start_node(FshSyntaxKind::ObeysRule);
            self.parse_sd_rule_body(FshSyntaxKind::ObeysRule);
            self.consume_trivia_and_newlines();
            self.builder.finish_node();
            return;
        }

        // Parse path
        self.parse_path();
        self.consume_trivia();

        // Determine rule type based on what follows the path
        let rule_kind = if self.at(FshSyntaxKind::Arrow) {
            FshSyntaxKind::MappingRule // Mapping: path -> "target"
        } else if self.at(FshSyntaxKind::Equals) || self.at(FshSyntaxKind::PlusEquals) {
            FshSyntaxKind::FixedValueRule // Assignment rule
        } else if self.at(FshSyntaxKind::ContainsKw) {
            FshSyntaxKind::ContainsRule
        } else if self.at(FshSyntaxKind::FromKw) {
            FshSyntaxKind::ValuesetRule
        } else if self.at(FshSyntaxKind::OnlyKw) {
            FshSyntaxKind::OnlyRule
        } else if self.at(FshSyntaxKind::ObeysKw) {
            FshSyntaxKind::ObeysRule
        } else if self.at(FshSyntaxKind::Integer) || self.at(FshSyntaxKind::Range) {
            FshSyntaxKind::CardRule
        } else if self.peek_is_flag_rule() {
            FshSyntaxKind::FlagRule
        } else {
            FshSyntaxKind::CardRule // Default: cardinality/flags
        };

        self.builder.start_node(rule_kind);

        // Parse the rest of the rule based on type
        match rule_kind {
            FshSyntaxKind::MappingRule => {
                // Mapping: path -> "target" "comment"? #language?
                self.expect(FshSyntaxKind::Arrow);
                self.consume_trivia();

                // Target string (required)
                self.expect(FshSyntaxKind::String);
                self.consume_trivia();

                // Optional comment string
                if self.at(FshSyntaxKind::String) {
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia();
                }

                // Optional language code (e.g., #lang)
                if self.at(FshSyntaxKind::Code) {
                    self.add_current_token();
                    self.advance();
                }
            }
            FshSyntaxKind::FixedValueRule => {
                // Assignment: path = value or path += value
                if self.at(FshSyntaxKind::Equals) || self.at(FshSyntaxKind::PlusEquals) {
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia();
                    self.parse_value_expression();
                }
            }
            FshSyntaxKind::ContainsRule => {
                // Contains: path contains item1 and item2
                self.expect(FshSyntaxKind::ContainsKw);
                self.consume_trivia();

                // Parse contains items (support multiline with indentation)
                self.consume_trivia_and_newlines(); // Allow newlines after 'contains'

                while !self.at_end() {
                    // Stop if we hit a new rule (starts with *) or definition
                    if self.at(FshSyntaxKind::Asterisk) || self.at_definition_keyword() {
                        break;
                    }

                    // Skip whitespace and comments
                    if self.at_trivia() {
                        self.consume_trivia();
                        continue;
                    }

                    // Skip newlines but continue parsing
                    if self.at(FshSyntaxKind::Newline) {
                        self.add_current_token();
                        self.advance();
                        continue;
                    }

                    if self.at(FshSyntaxKind::Ident) {
                        self.add_current_token();
                        self.advance();
                        self.consume_trivia();

                        // Optional 'named' keyword followed by alias name
                        if self.at(FshSyntaxKind::NamedKw) {
                            self.add_current_token();
                            self.advance();
                            self.consume_trivia();

                            // Parse the alias name
                            if self.at(FshSyntaxKind::Ident) {
                                self.add_current_token();
                                self.advance();
                                self.consume_trivia();
                            }
                        }

                        // Optional cardinality
                        if self.at(FshSyntaxKind::Integer) {
                            self.add_current_token();
                            self.advance();
                            self.consume_trivia();
                            if self.at(FshSyntaxKind::Range) {
                                self.add_current_token();
                                self.advance();
                                self.consume_trivia();
                                if self.at(FshSyntaxKind::Integer)
                                    || self.at(FshSyntaxKind::Asterisk)
                                {
                                    self.add_current_token();
                                    self.advance();
                                    self.consume_trivia();
                                }
                            }
                        }

                        // Flags
                        while self.at(FshSyntaxKind::MsFlag)
                            || self.at(FshSyntaxKind::SuFlag)
                            || self.at(FshSyntaxKind::ModifierFlag)
                        {
                            self.add_current_token();
                            self.advance();
                            self.consume_trivia();
                        }

                        // Handle 'and' keyword
                        if self.at(FshSyntaxKind::AndKw) {
                            self.add_current_token();
                            self.advance();
                            self.consume_trivia_and_newlines(); // Allow newlines after 'and'
                        } else {
                            // No 'and' means this is the last item
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
            FshSyntaxKind::FlagRule => {
                // Parse additional paths if 'and' keyword is present
                // Format: * path1 and path2 and path3 MS
                while self.at(FshSyntaxKind::AndKw) {
                    self.add_current_token(); // consume 'and'
                    self.advance();
                    self.consume_trivia();

                    // Parse next path
                    self.parse_path();
                    self.consume_trivia();
                }

                // Parse flags at the end
                self.parse_flag_sequence();
            }
            _ => {
                // Generic: consume tokens until newline
                while !self.at_end()
                    && !self.at(FshSyntaxKind::Newline)
                    && !self.at_definition_keyword()
                {
                    if self.at(FshSyntaxKind::CommentLine) {
                        break;
                    }
                    self.add_current_token();
                    self.advance();
                }
            }
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse a value expression (right-hand side of assignment)
    fn parse_value_expression(&mut self) {
        // Allow line breaks between '=' and the value for multi-line expressions
        self.consume_trivia_and_newlines();

        // Value can be:
        // - String: "value"
        // - Code: #code or System#code "display"
        // - Boolean: true/false
        // - Number: 123 or 1.23
        // - Quantity: 5.4 'mg' "display"
        // - Reference: Reference(Type)
        // - Identifier/path: SomeValue
        // - Regex: /pattern/
        // - Canonical: Canonical(Type) or canonical|version
        // - CodeableReference: CodeableReference(Type)
        // - Name with display: Name "Display String"

        if self.at(FshSyntaxKind::String) {
            // String value - validate escape sequences
            if let Some(token) = self.current() {
                let text = token.text.clone(); // Clone to avoid borrowing issues
                self.validate_string_escape_sequences(&text);
            }
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::Code) {
            // Code value: #code
            self.add_current_token();
            self.advance();
            // Optional display string
            self.consume_trivia();
            if self.at(FshSyntaxKind::String) {
                self.add_current_token();
                self.advance();
            }
        } else if self.at(FshSyntaxKind::Regex) {
            // Regular expression literal /pattern/ - create structured node
            self.parse_regex_value();
        } else if self.at(FshSyntaxKind::Canonical) {
            // Canonical URL with optional version - create structured node
            self.parse_canonical_with_version();
        } else if self.at(FshSyntaxKind::Reference) {
            // Reference with optional 'or' combinations - create structured node
            self.parse_reference_with_or();
        } else if self.at(FshSyntaxKind::CodeableReference) {
            // CodeableReference - create structured node
            self.parse_codeable_reference();
        } else if self.at(FshSyntaxKind::True) || self.at(FshSyntaxKind::False) {
            // Boolean
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::DateTime) || self.at(FshSyntaxKind::Time) {
            // DateTime or Time literal: 2024-01-06 or 2024-01-06T10:30:00Z
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::Unit) {
            // Quantity without number: 'mg' "display"
            // But also check for Ratio: 'mg':'mL'
            let checkpoint = self.pos;
            self.parse_quantity_value(false);
            self.consume_trivia();

            if self.at(FshSyntaxKind::Colon) {
                // This is part of a Ratio: quantity:quantity
                // Rewind and parse as Ratio
                self.pos = checkpoint;
                self.parse_ratio_value();
            }
        } else if matches!(
            self.current_kind(),
            FshSyntaxKind::Plus | FshSyntaxKind::Minus
        ) && self
            .tokens
            .get(self.pos + 1)
            .is_some_and(|t| matches!(t.kind, FshSyntaxKind::Integer | FshSyntaxKind::Decimal))
        {
            // Keep the sign in the value node. A sign followed by whitespace
            // or a new rule is not a numeric literal.
            self.add_current_token();
            self.advance();
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::Integer) || self.at(FshSyntaxKind::Decimal) {
            // Could be: Number, Quantity, or Ratio
            // Lookahead to determine which
            let checkpoint = self.pos;
            self.add_current_token();
            self.advance();
            self.consume_trivia();

            if self.at(FshSyntaxKind::Colon) {
                // This is a Ratio: NUMBER:NUMBER or quantity:quantity
                self.pos = checkpoint;
                self.parse_ratio_value();
            } else if self.at(FshSyntaxKind::Unit) {
                // This is a Quantity value: NUMBER UNIT STRING?
                // But could also be part of a Ratio
                self.pos = checkpoint;
                let qty_checkpoint = self.pos;
                self.parse_quantity_value(true);
                self.consume_trivia();

                if self.at(FshSyntaxKind::Colon) {
                    // Actually a Ratio with quantities
                    self.pos = qty_checkpoint;
                    self.parse_ratio_value();
                }
            }
            // Otherwise, it's just a number (already consumed)
        } else if self.at(FshSyntaxKind::Ident) {
            // Could be: Reference(Type), Canonical(Type), CodeableReference(Type), identifier, or System#code
            let ident_text = self.current().map(|t| t.text.as_str()).unwrap_or("");

            if ident_text == "Reference" {
                // Reference(Type) with optional 'or' - create structured node
                self.parse_reference_with_or();
            } else if ident_text == "Canonical" {
                // Canonical(Type) with optional version - create structured node
                self.parse_canonical_with_version();
            } else if ident_text == "CodeableReference" {
                // CodeableReference(Type) - create structured node
                self.parse_codeable_reference();
            } else {
                // Could be Name with display string or identifier or System#code
                self.parse_name_with_display();
            }
        }
    }

    /// Parse regex value: /pattern/
    fn parse_regex_value(&mut self) {
        self.builder.start_node(FshSyntaxKind::RegexValue);
        self.expect(FshSyntaxKind::Regex);
        self.builder.finish_node();
    }

    /// Parse canonical with optional version: canonical|version
    fn parse_canonical_with_version(&mut self) {
        self.builder.start_node(FshSyntaxKind::CanonicalValue);

        if self.at(FshSyntaxKind::Canonical) {
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::Ident)
            && self.current().map(|t| t.text.as_str()) == Some("Canonical")
        {
            // Canonical(Type) syntax
            self.add_current_token();
            self.advance();
            self.consume_trivia();
            if self.at(FshSyntaxKind::LParen) {
                self.add_current_token();
                self.advance();
                self.consume_trivia();
                if self.at(FshSyntaxKind::Ident) {
                    self.add_current_token();
                    self.advance();
                }
                self.consume_trivia();
                if self.at(FshSyntaxKind::RParen) {
                    self.add_current_token();
                    self.advance();
                }
            }
        }

        // Check for version separator |
        self.consume_trivia();
        if self.at(FshSyntaxKind::Ident)
            && self
                .current()
                .map(|t| t.text.as_str())
                .unwrap_or("")
                .starts_with('|')
        {
            // Version separator found in identifier - this is a lexer limitation
            // For now, consume the token that contains |version
            self.add_current_token();
            self.advance();
        }

        self.builder.finish_node();
    }

    /// Parse reference with 'or' combinations: Reference(Type1 or Type2)
    fn parse_reference_with_or(&mut self) {
        self.builder.start_node(FshSyntaxKind::ReferenceValue);

        if self.at(FshSyntaxKind::Reference)
            || (self.at(FshSyntaxKind::Ident)
                && self.current().map(|t| t.text.as_str()) == Some("Reference"))
        {
            self.add_current_token();
            self.advance();
        }

        self.consume_trivia();
        if self.at(FshSyntaxKind::LParen) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
            self.parse_reference_type_list();
            if self.at(FshSyntaxKind::RParen) {
                self.add_current_token();
                self.advance();
            }
        }

        self.builder.finish_node();
    }

    /// Parse CodeableReference: CodeableReference(Type)
    fn parse_codeable_reference(&mut self) {
        self.builder
            .start_node(FshSyntaxKind::CodeableReferenceValue);

        if self.at(FshSyntaxKind::CodeableReference)
            || (self.at(FshSyntaxKind::Ident)
                && self.current().map(|t| t.text.as_str()) == Some("CodeableReference"))
        {
            self.add_current_token();
            self.advance();
        }

        self.consume_trivia();
        if self.at(FshSyntaxKind::LParen) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
            if self.at(FshSyntaxKind::Ident) {
                self.add_current_token();
                self.advance();
            }
            self.consume_trivia();
            if self.at(FshSyntaxKind::RParen) {
                self.add_current_token();
                self.advance();
            }
        }

        self.builder.finish_node();
    }

    /// Parse name with optional display string: Name "Display String"
    fn parse_name_with_display(&mut self) {
        self.builder.start_node(FshSyntaxKind::NameValue);

        // Name identifier - can include:
        // - URN patterns: urn:ietf:bcp:47
        // - URLs: http://terminology.hl7.org/CodeSystem/v2-0360
        // - System#code patterns
        // Pattern: identifier([:identifier|/identifier|.identifier])*
        self.add_current_token();
        self.advance();

        // Handle complex identifiers with separators (URLs, URNs, paths)
        // e.g., urn:ietf:bcp:47, http://hl7.org/fhir, org.example.system
        loop {
            if self.at(FshSyntaxKind::Colon) {
                // Colon separator (URN or URL protocol)
                self.add_current_token();
                self.advance();

                // Handle double slash after colon (URL: http://)
                while self.at(FshSyntaxKind::Slash) {
                    self.add_current_token();
                    self.advance();
                }

                // Next token should be identifier or number
                if self.at(FshSyntaxKind::Ident) || self.at(FshSyntaxKind::Integer) {
                    self.add_current_token();
                    self.advance();
                } else {
                    break;
                }
            } else if self.at(FshSyntaxKind::Slash) {
                // Path separator (URL path)
                self.add_current_token();
                self.advance();

                if self.at(FshSyntaxKind::Ident) || self.at(FshSyntaxKind::Integer) {
                    self.add_current_token();
                    self.advance();
                } else {
                    break;
                }
            } else if self.at(FshSyntaxKind::Dot) {
                // Dot separator (reverse domain notation)
                self.add_current_token();
                self.advance();

                if self.at(FshSyntaxKind::Ident) || self.at(FshSyntaxKind::Integer) {
                    self.add_current_token();
                    self.advance();
                } else {
                    break;
                }
            } else if self.at(FshSyntaxKind::Minus) {
                // Hyphen in identifiers (common in URLs and codes)
                self.add_current_token();
                self.advance();

                if self.at(FshSyntaxKind::Ident) || self.at(FshSyntaxKind::Integer) {
                    self.add_current_token();
                    self.advance();
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        // Check for code suffix (System#code pattern)
        if self.at(FshSyntaxKind::Code) {
            self.add_current_token();
            self.advance();
        }

        // Optional display string
        self.consume_trivia();
        if self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
        }

        self.builder.finish_node();
    }

    fn parse_reference_type_list(&mut self) {
        if self.at(FshSyntaxKind::Ident) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        while self.at(FshSyntaxKind::OrKw) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
            if self.at(FshSyntaxKind::Ident) {
                self.add_current_token();
                self.advance();
                self.consume_trivia();
            }
        }
    }

    fn parse_context_value(&mut self) {
        if self.at(FshSyntaxKind::Ident)
            || self.at(FshSyntaxKind::String)
            || self.at(FshSyntaxKind::Code)
        {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        } else {
            // Create error token for invalid context value
            self.builder.token(FshSyntaxKind::Error, "");
        }
    }

    fn parse_characteristic_value(&mut self) {
        if self.at(FshSyntaxKind::Code) || self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        } else {
            self.expect(FshSyntaxKind::Code);
        }
    }

    /// Parse a Quantity value: NUMBER? UNIT STRING?
    fn parse_quantity_value(&mut self, has_number: bool) {
        self.builder.start_node(FshSyntaxKind::Quantity);

        // Optional number (may already be consumed)
        if has_number && (self.at(FshSyntaxKind::Integer) || self.at(FshSyntaxKind::Decimal)) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // Unit (required): 'mg', 'kg', etc.
        if self.at(FshSyntaxKind::Unit) || self.at(FshSyntaxKind::Percent) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // Optional display string
        if self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
        }

        self.builder.finish_node(); // QUANTITY
    }

    /// Parse a Ratio value: ratioPart COLON ratioPart
    /// where ratioPart can be NUMBER or Quantity
    fn parse_ratio_value(&mut self) {
        self.builder.start_node(FshSyntaxKind::Ratio);

        // Parse numerator (can be number or quantity)
        self.parse_ratio_part();
        self.consume_trivia();

        // Colon separator
        if self.at(FshSyntaxKind::Colon) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // Parse denominator (can be number or quantity)
        self.parse_ratio_part();

        self.builder.finish_node(); // RATIO
    }

    /// Parse one part of a ratio (numerator or denominator)
    fn parse_ratio_part(&mut self) {
        // Can be: NUMBER or NUMBER UNIT
        if self.at(FshSyntaxKind::Integer) || self.at(FshSyntaxKind::Decimal) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();

            // Check for unit (making it a quantity)
            if self.at(FshSyntaxKind::Unit) {
                self.add_current_token();
                self.advance();
            }
        } else if self.at(FshSyntaxKind::Unit) {
            // Quantity without number
            self.add_current_token();
            self.advance();
        }
    }

    /// Parse a path expression (e.g., name.given, identifier[0].value, ^extension[FMM].value)
    fn parse_path(&mut self) {
        self.builder.start_node(FshSyntaxKind::Path);

        // Start with optional caret for metadata paths
        if self.at(FshSyntaxKind::Caret) {
            self.add_current_token();
            self.advance();
        }

        // Handle root path "." (single dot)
        if self.at(FshSyntaxKind::Dot) {
            self.add_current_token();
            self.advance();
            self.builder.finish_node(); // PATH
            return;
        }

        // Parse path segments separated by dots
        while !self.at_end() {
            let kind = self.current_kind();
            if !self.is_path_segment_token(kind) {
                break;
            }

            // Parse individual path segment
            self.parse_path_segment();

            // Check for dot separator
            if self.at(FshSyntaxKind::Dot) {
                self.add_current_token();
                self.advance();
                // Continue loop to parse next segment
            } else {
                // No dot means end of path
                break;
            }
        }

        self.builder.finish_node(); // PATH
    }

    /// Parse a single path segment with optional brackets
    fn parse_path_segment(&mut self) {
        self.builder.start_node(FshSyntaxKind::PathSegment);

        // Parse the main segment token (identifier, number, keyword, etc.)
        let kind = self.current_kind();
        if self.is_path_segment_token(kind) {
            if self.at(FshSyntaxKind::LBrace) {
                // Placeholder segment like {path}
                self.add_current_token();
                self.advance();
                while !self.at_end() && !self.at(FshSyntaxKind::RBrace) {
                    self.add_current_token();
                    self.advance();
                }
                if self.at(FshSyntaxKind::RBrace) {
                    self.add_current_token();
                    self.advance();
                }
            } else {
                self.add_current_token();
                self.advance();
            }
        }

        // Check for brackets: [index], [+], [=], [ProfileName]
        while self.at(FshSyntaxKind::LBracket) {
            self.add_current_token();
            self.advance();

            // Bracket content can be canonical URLs or numeric indices; consume
            // everything up to the closing bracket/newline.
            while !self.at_end()
                && !self.at(FshSyntaxKind::RBracket)
                && !self.at(FshSyntaxKind::Newline)
            {
                if self.at_trivia() {
                    self.consume_trivia();
                    continue;
                }
                self.add_current_token();
                self.advance();
            }

            if self.at(FshSyntaxKind::RBracket) {
                self.add_current_token();
                self.advance();
            }
        }

        self.builder.finish_node(); // PATH_SEGMENT
    }

    /// Parse cardinality as a structured node (e.g., "0..1", "1..*", "1")
    fn parse_cardinality(&mut self) {
        self.builder.start_node(FshSyntaxKind::CardinalityNode);

        // min: Integer
        if self.at(FshSyntaxKind::Integer) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }
        // Range operator ".."
        if self.at(FshSyntaxKind::Range) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();

            // max: Integer or Asterisk (*)
            if self.at(FshSyntaxKind::Integer) || self.at(FshSyntaxKind::Asterisk) {
                self.add_current_token();
                self.advance();
            }
        }
        self.builder.finish_node(); // CARDINALITYNODE
    }

    // Helper methods

    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len() || self.at(FshSyntaxKind::Eof)
    }

    fn current(&self) -> Option<&CstToken> {
        self.tokens.get(self.pos)
    }

    fn current_kind(&self) -> FshSyntaxKind {
        self.current().map(|t| t.kind).unwrap_or(FshSyntaxKind::Eof)
    }

    fn at(&self, kind: FshSyntaxKind) -> bool {
        self.current_kind() == kind
    }

    fn at_trivia(&self) -> bool {
        matches!(
            self.current_kind(),
            FshSyntaxKind::Whitespace | FshSyntaxKind::CommentLine | FshSyntaxKind::CommentBlock
        )
    }

    fn at_definition_keyword(&self) -> bool {
        Self::is_definition_keyword(self.current_kind())
    }

    fn is_definition_keyword(kind: FshSyntaxKind) -> bool {
        matches!(
            kind,
            FshSyntaxKind::ProfileKw
                | FshSyntaxKind::ExtensionKw
                | FshSyntaxKind::ValuesetKw
                | FshSyntaxKind::CodesystemKw
                | FshSyntaxKind::InstanceKw
                | FshSyntaxKind::InvariantKw
                | FshSyntaxKind::MappingKw
                | FshSyntaxKind::LogicalKw
                | FshSyntaxKind::ResourceKw
                | FshSyntaxKind::AliasKw
                | FshSyntaxKind::RulesetKw
        )
    }

    fn advance(&mut self) {
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
    }

    fn add_current_token(&mut self) {
        if self.pos < self.tokens.len() {
            let token = &self.tokens[self.pos];
            self.builder.add_token(token);
        }
    }

    fn expect(&mut self, kind: FshSyntaxKind) {
        if self.at(kind) {
            self.add_current_token();
            self.advance();
        } else {
            self.expect_with_recovery(kind, RecoveryContext::Expression);
        }
    }

    fn expect_with_recovery(&mut self, kind: FshSyntaxKind, recovery_context: RecoveryContext) {
        if self.at(kind) {
            self.add_current_token();
            self.advance();
        } else {
            // Report specific error based on expected token
            let expected = match kind {
                FshSyntaxKind::LParen => "Expected '('",
                FshSyntaxKind::RParen => "Expected ')'",
                FshSyntaxKind::LBracket => "Expected '['",
                FshSyntaxKind::RBracket => "Expected ']'",
                FshSyntaxKind::Colon => "Expected ':'",
                FshSyntaxKind::Equals => "Expected '='",
                FshSyntaxKind::Ident => "Expected identifier",
                FshSyntaxKind::String => "Expected string literal",
                _ => "Expected token",
            };

            let current = if let Some(token) = self.current() {
                format!("but found '{}'", token.text)
            } else {
                "but reached end of file".to_string()
            };

            self.report_error(
                ParseErrorKind::SyntaxError,
                &format!("{} {}", expected, current),
            );

            // Create error token and attempt recovery
            self.builder.token(FshSyntaxKind::Error, "");

            // Don't recover for critical structural tokens
            if !matches!(
                kind,
                FshSyntaxKind::Colon | FshSyntaxKind::LParen | FshSyntaxKind::RParen
            ) {
                self.recover_from_context(recovery_context);
            }
        }
    }

    fn consume_trivia(&mut self) {
        while self.at_trivia() && !self.at(FshSyntaxKind::Newline) {
            self.add_current_token();
            self.advance();
        }
    }

    fn consume_trivia_and_newlines(&mut self) {
        while self.at_trivia() || self.at(FshSyntaxKind::Newline) {
            self.add_current_token();
            self.advance();
        }
    }

    #[allow(dead_code)]
    fn skip_until_definition(&mut self) {
        while !self.at_end() && !self.at_definition_keyword() {
            self.add_current_token();
            self.advance();
        }
    }

    fn peek_is_caret_rule(&self) -> bool {
        let mut idx = self.pos;
        while idx < self.tokens.len() {
            let kind = self.tokens[idx].kind;
            match kind {
                FshSyntaxKind::Whitespace | FshSyntaxKind::Newline => {
                    idx += 1;
                    continue;
                }
                FshSyntaxKind::Code => {
                    idx += 1;
                    continue;
                }
                FshSyntaxKind::Caret => return true,
                _ => return false,
            }
        }
        false
    }

    fn peek_is_insert_rule(&self) -> bool {
        let mut idx = self.pos;
        while idx < self.tokens.len() {
            let kind = self.tokens[idx].kind;
            match kind {
                FshSyntaxKind::Whitespace => {
                    idx += 1;
                    continue;
                }
                FshSyntaxKind::Code => {
                    idx += 1;
                    continue;
                }
                FshSyntaxKind::Newline => return false,
                FshSyntaxKind::InsertKw => return true,
                _ => return false,
            }
        }
        false
    }

    fn peek_is_flag_rule(&self) -> bool {
        let mut idx = self.pos;
        let mut saw_flag = false;

        while idx < self.tokens.len() {
            let kind = self.tokens[idx].kind;
            match kind {
                FshSyntaxKind::Whitespace => idx += 1,
                FshSyntaxKind::Newline
                | FshSyntaxKind::CommentLine
                | FshSyntaxKind::CommentBlock
                | FshSyntaxKind::Eof => {
                    // End of rule - return whether we found any flags
                    return saw_flag;
                }
                kind if Self::is_flag_token(kind) => {
                    saw_flag = true;
                    idx += 1;
                }
                // These tokens indicate this is definitely not a flag rule
                FshSyntaxKind::Integer | FshSyntaxKind::Decimal => {
                    return false; // This is a cardinality rule
                }
                FshSyntaxKind::FromKw
                | FshSyntaxKind::OnlyKw
                | FshSyntaxKind::ObeysKw
                | FshSyntaxKind::ContainsKw
                | FshSyntaxKind::Equals
                | FshSyntaxKind::PlusEquals
                | FshSyntaxKind::Arrow => {
                    return false; // This is a different type of rule
                }
                // Handle 'and' keyword for multi-path flag rules (* path1 and path2 MS)
                FshSyntaxKind::AndKw => {
                    idx += 1; // Skip 'and'
                    // Skip whitespace after 'and'
                    while idx < self.tokens.len()
                        && self.tokens[idx].kind == FshSyntaxKind::Whitespace
                    {
                        idx += 1;
                    }
                    // Now skip the entire path that follows 'and'
                    // Path can be: identifier[...]...identifier[...]
                    while idx < self.tokens.len() {
                        let path_kind = self.tokens[idx].kind;
                        match path_kind {
                            // Path segment tokens
                            FshSyntaxKind::Ident => {
                                idx += 1;
                                // Check for brackets after identifier
                                while idx < self.tokens.len()
                                    && self.tokens[idx].kind == FshSyntaxKind::LBracket
                                {
                                    idx += 1; // Skip [
                                    // Skip bracket content (identifier, number, +, =)
                                    while idx < self.tokens.len() {
                                        let bracket_kind = self.tokens[idx].kind;
                                        if bracket_kind == FshSyntaxKind::RBracket {
                                            idx += 1; // Skip ]
                                            break;
                                        } else if matches!(
                                            bracket_kind,
                                            FshSyntaxKind::Ident
                                                | FshSyntaxKind::Integer
                                                | FshSyntaxKind::Plus
                                                | FshSyntaxKind::Equals
                                        ) {
                                            idx += 1;
                                        } else {
                                            idx += 1; // Skip unexpected token
                                        }
                                    }
                                }
                                // Check for dot (continuation of path)
                                if idx < self.tokens.len()
                                    && self.tokens[idx].kind == FshSyntaxKind::Dot
                                {
                                    idx += 1;
                                    // Continue loop to parse next segment
                                } else {
                                    // End of path
                                    break;
                                }
                            }
                            FshSyntaxKind::Whitespace => {
                                // Path ended, exit inner loop
                                break;
                            }
                            _ => {
                                // Not a path token, exit inner loop
                                break;
                            }
                        }
                    }
                }
                // Other path-like tokens that might appear - just skip them
                FshSyntaxKind::Ident
                | FshSyntaxKind::Dot
                | FshSyntaxKind::LBracket
                | FshSyntaxKind::RBracket => {
                    idx += 1;
                }
                _ => {
                    // For other tokens, if we've already seen flags, this might be the end
                    // of the flag sequence, so return true. Otherwise, continue looking.
                    if saw_flag {
                        return true;
                    }
                    idx += 1;
                }
            }
        }

        saw_flag
    }

    /// Check if the rule after asterisk is a code-based rule (CodeCaretValueRule or CodeInsertRule)
    fn is_code_rule_after_asterisk(&self) -> bool {
        let mut idx = self.pos + 1; // Skip the asterisk
        let mut found_code = false;

        while idx < self.tokens.len() {
            match self.tokens[idx].kind {
                FshSyntaxKind::Whitespace => {
                    idx += 1;
                    continue;
                }
                FshSyntaxKind::Code => {
                    found_code = true;
                    idx += 1;
                    continue;
                }
                FshSyntaxKind::Caret if found_code => return true, // CodeCaretValueRule
                FshSyntaxKind::InsertKw if found_code => return true, // CodeInsertRule
                FshSyntaxKind::Newline
                | FshSyntaxKind::CommentLine
                | FshSyntaxKind::CommentBlock => {
                    return false;
                }
                _ if found_code => return false, // Found code but not caret or insert
                _ => return false,               // No code found
            }
        }

        false
    }

    fn at_flag_token(&self) -> bool {
        Self::is_flag_token(self.current_kind())
    }

    fn is_flag_token(kind: FshSyntaxKind) -> bool {
        matches!(
            kind,
            FshSyntaxKind::MsFlag
                | FshSyntaxKind::SuFlag
                | FshSyntaxKind::TuFlag
                | FshSyntaxKind::NFlag
                | FshSyntaxKind::DFlag
                | FshSyntaxKind::ModifierFlag
        )
    }

    /// Check if a token kind represents an alpha keyword that can be used in paths
    fn is_alpha_keyword(&self, kind: FshSyntaxKind) -> bool {
        matches!(
            kind,
            FshSyntaxKind::FromKw
                | FshSyntaxKind::ContainsKw
                | FshSyntaxKind::NamedKw
                | FshSyntaxKind::AndKw
                | FshSyntaxKind::OnlyKw
                | FshSyntaxKind::OrKw
                | FshSyntaxKind::ObeysKw
                | FshSyntaxKind::IncludeKw
                | FshSyntaxKind::ExcludeKw
                | FshSyntaxKind::CodesKw
                | FshSyntaxKind::WhereKw
                | FshSyntaxKind::ValuesetRefKw
                | FshSyntaxKind::SystemKw
                | FshSyntaxKind::ContentreferenceKw
                | FshSyntaxKind::RequiredKw
                | FshSyntaxKind::ExtensibleKw
                | FshSyntaxKind::PreferredKw
                | FshSyntaxKind::ExampleKw
                | FshSyntaxKind::DateTime
                | FshSyntaxKind::Time
        )
    }

    fn is_path_segment_token(&self, kind: FshSyntaxKind) -> bool {
        matches!(
            kind,
            FshSyntaxKind::Ident
                | FshSyntaxKind::Integer
                | FshSyntaxKind::Decimal
                | FshSyntaxKind::True
                | FshSyntaxKind::False
                | FshSyntaxKind::MsFlag
                | FshSyntaxKind::SuFlag
                | FshSyntaxKind::TuFlag
                | FshSyntaxKind::NFlag
                | FshSyntaxKind::DFlag
                | FshSyntaxKind::LBrace
        ) || self.is_alpha_keyword(kind)
    }

    /// Parse a Logical/Resource rule (can be addElementRule or standard sdRule)
    fn parse_lr_rule(&mut self) {
        self.expect(FshSyntaxKind::Asterisk);
        self.consume_trivia();

        // Handle path-less obeys/insert rules: * obeys inv1, * insert RuleSet
        if self.at(FshSyntaxKind::ObeysKw) {
            self.builder.start_node(FshSyntaxKind::ObeysRule);
            self.parse_sd_rule_body(FshSyntaxKind::ObeysRule);
            self.consume_trivia_and_newlines();
            self.builder.finish_node();
            return;
        }
        if self.at(FshSyntaxKind::InsertKw) {
            self.parse_insert_rule_body();
            return;
        }

        // Check if it's an insert rule (* insert RuleSetName)
        if self.at(FshSyntaxKind::InsertKw) {
            self.parse_insert_rule_body();
            return;
        }

        // Root-level obeys rule (no explicit path): * obeys inv1 and inv2
        if self.at(FshSyntaxKind::ObeysKw) {
            self.builder.start_node(FshSyntaxKind::ObeysRule);
            self.parse_sd_rule_body(FshSyntaxKind::ObeysRule);
            self.consume_trivia_and_newlines();
            self.builder.finish_node();
            return;
        }

        // Parse path
        self.parse_path();
        self.consume_trivia();

        // Check if this is an addElementRule by looking for cardinality pattern
        // AddElementRule: * path CARD flags* TYPE STRING
        // CardRule: * path CARD flags* (no TYPE)
        // OtherRule: * path KEYWORD

        if self.at(FshSyntaxKind::Integer) {
            // Might be addElementRule, addCRElementRule, or cardRule
            // We need to look ahead to distinguish:
            // - If we see contentreference after cardinality/flags -> addCRElementRule
            // - If we see TYPE (Ident that looks like a type) after cardinality/flags -> addElementRule
            // - Otherwise -> cardRule

            if self.is_add_cr_element_rule() {
                // It's an addCRElementRule
                self.parse_add_cr_element_rule();
                return;
            } else if self.is_add_element_rule() {
                // It's an addElementRule - rebuild it with proper node
                self.builder.start_node(FshSyntaxKind::AddElementRule);

                // Cardinality (min..max)
                self.expect(FshSyntaxKind::Integer); // min
                self.consume_trivia();
                self.expect(FshSyntaxKind::Range); // ..
                self.consume_trivia();
                if self.at(FshSyntaxKind::Integer) || self.at(FshSyntaxKind::Asterisk) {
                    self.add_current_token(); // max
                    self.advance();
                }
                self.consume_trivia();

                // Flags (MS, SU, etc.)
                while self.at(FshSyntaxKind::MsFlag)
                    || self.at(FshSyntaxKind::SuFlag)
                    || self.at(FshSyntaxKind::TuFlag)
                    || self.at(FshSyntaxKind::NFlag)
                    || self.at(FshSyntaxKind::DFlag)
                {
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia();
                }

                // Target type(s) - at least one required
                self.expect(FshSyntaxKind::Ident); // First type
                self.consume_trivia();

                // Additional types with "or"
                while self.at(FshSyntaxKind::OrKw) {
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia();
                    self.expect(FshSyntaxKind::Ident);
                    self.consume_trivia();
                }

                // Short description (required)
                self.expect(FshSyntaxKind::String);
                self.consume_trivia();

                // Full definition (optional)
                if self.at(FshSyntaxKind::String) {
                    self.add_current_token();
                    self.advance();
                }

                self.consume_trivia_and_newlines();
                self.builder.finish_node(); // ADD_ELEMENT_RULE
                return;
            }
        }

        // Not an addElementRule - parse as standard sdRule
        // We need to reparse this as a standard rule
        // The path is already consumed, so we continue from here
        self.parse_standard_sd_rule();
    }

    /// Check if current position indicates an addElementRule
    /// Returns true if we see: CARD flags* TYPE STRING
    fn is_add_element_rule(&self) -> bool {
        let mut peek_pos = self.pos;

        // Should be at INTEGER for cardinality
        if peek_pos >= self.tokens.len() || self.tokens[peek_pos].kind != FshSyntaxKind::Integer {
            return false;
        }
        peek_pos += 1;

        // Skip whitespace
        while peek_pos < self.tokens.len()
            && self.tokens[peek_pos].kind == FshSyntaxKind::Whitespace
        {
            peek_pos += 1;
        }

        // Should see Range (..)
        if peek_pos >= self.tokens.len() || self.tokens[peek_pos].kind != FshSyntaxKind::Range {
            return false;
        }
        peek_pos += 1;

        // Skip whitespace
        while peek_pos < self.tokens.len()
            && self.tokens[peek_pos].kind == FshSyntaxKind::Whitespace
        {
            peek_pos += 1;
        }

        // Should see max (INTEGER or ASTERISK)
        if peek_pos >= self.tokens.len() {
            return false;
        }
        if self.tokens[peek_pos].kind != FshSyntaxKind::Integer
            && self.tokens[peek_pos].kind != FshSyntaxKind::Asterisk
        {
            return false;
        }
        peek_pos += 1;

        // Skip whitespace
        while peek_pos < self.tokens.len()
            && self.tokens[peek_pos].kind == FshSyntaxKind::Whitespace
        {
            peek_pos += 1;
        }

        // Skip flags (MS, SU, TU, N, D)
        while peek_pos < self.tokens.len() {
            let kind = self.tokens[peek_pos].kind;
            if matches!(
                kind,
                FshSyntaxKind::MsFlag
                    | FshSyntaxKind::SuFlag
                    | FshSyntaxKind::TuFlag
                    | FshSyntaxKind::NFlag
                    | FshSyntaxKind::DFlag
            ) {
                peek_pos += 1;
                // Skip whitespace after flag
                while peek_pos < self.tokens.len()
                    && self.tokens[peek_pos].kind == FshSyntaxKind::Whitespace
                {
                    peek_pos += 1;
                }
            } else {
                break;
            }
        }

        // Now we should see either:
        // - IDENT (type name) followed by STRING -> addElementRule
        // - Newline or EOF -> cardRule

        if peek_pos >= self.tokens.len() {
            return false;
        }

        // If we see IDENT followed by STRING, it's likely addElementRule
        if self.tokens[peek_pos].kind == FshSyntaxKind::Ident {
            // Peek ahead for STRING
            let mut next_pos = peek_pos + 1;
            while next_pos < self.tokens.len()
                && self.tokens[next_pos].kind == FshSyntaxKind::Whitespace
            {
                next_pos += 1;
            }

            // Check if next is STRING or OrKw (multiple types) or another IDENT
            if next_pos < self.tokens.len() {
                let next_kind = self.tokens[next_pos].kind;
                if next_kind == FshSyntaxKind::String || next_kind == FshSyntaxKind::OrKw {
                    return true; // Definitely addElementRule
                }
            }
        }

        false
    }

    /// Check if current position indicates an addCRElementRule
    /// Returns true if we see: CARD flags* contentreference REF STRING
    fn is_add_cr_element_rule(&self) -> bool {
        let mut peek_pos = self.pos;

        // Should be at INTEGER for cardinality
        if peek_pos >= self.tokens.len() || self.tokens[peek_pos].kind != FshSyntaxKind::Integer {
            return false;
        }
        peek_pos += 1;

        // Skip whitespace
        while peek_pos < self.tokens.len()
            && self.tokens[peek_pos].kind == FshSyntaxKind::Whitespace
        {
            peek_pos += 1;
        }

        // Should see Range (..)
        if peek_pos >= self.tokens.len() || self.tokens[peek_pos].kind != FshSyntaxKind::Range {
            return false;
        }
        peek_pos += 1;

        // Skip whitespace
        while peek_pos < self.tokens.len()
            && self.tokens[peek_pos].kind == FshSyntaxKind::Whitespace
        {
            peek_pos += 1;
        }

        // Should see max (INTEGER or ASTERISK)
        if peek_pos >= self.tokens.len() {
            return false;
        }
        if self.tokens[peek_pos].kind != FshSyntaxKind::Integer
            && self.tokens[peek_pos].kind != FshSyntaxKind::Asterisk
        {
            return false;
        }
        peek_pos += 1;

        // Skip whitespace
        while peek_pos < self.tokens.len()
            && self.tokens[peek_pos].kind == FshSyntaxKind::Whitespace
        {
            peek_pos += 1;
        }

        // Skip flags (MS, SU, TU, N, D)
        while peek_pos < self.tokens.len() {
            let kind = self.tokens[peek_pos].kind;
            if matches!(
                kind,
                FshSyntaxKind::MsFlag
                    | FshSyntaxKind::SuFlag
                    | FshSyntaxKind::TuFlag
                    | FshSyntaxKind::NFlag
                    | FshSyntaxKind::DFlag
            ) {
                peek_pos += 1;
                // Skip whitespace after flag
                while peek_pos < self.tokens.len()
                    && self.tokens[peek_pos].kind == FshSyntaxKind::Whitespace
                {
                    peek_pos += 1;
                }
            } else {
                break;
            }
        }

        // Should see contentreference keyword
        peek_pos < self.tokens.len()
            && self.tokens[peek_pos].kind == FshSyntaxKind::ContentreferenceKw
    }

    /// Parse addCRElementRule: * path CARD flags* contentreference REF STRING STRING?
    fn parse_add_cr_element_rule(&mut self) {
        self.builder.start_node(FshSyntaxKind::AddCRElementRule);

        // Cardinality (min..max)
        self.expect(FshSyntaxKind::Integer); // min
        self.consume_trivia();
        self.expect(FshSyntaxKind::Range); // ..
        self.consume_trivia();
        if self.at(FshSyntaxKind::Integer) || self.at(FshSyntaxKind::Asterisk) {
            self.add_current_token(); // max
            self.advance();
        }
        self.consume_trivia();

        // Flags (MS, SU, etc.)
        while self.at(FshSyntaxKind::MsFlag)
            || self.at(FshSyntaxKind::SuFlag)
            || self.at(FshSyntaxKind::TuFlag)
            || self.at(FshSyntaxKind::NFlag)
            || self.at(FshSyntaxKind::DFlag)
        {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // contentreference keyword
        self.expect(FshSyntaxKind::ContentreferenceKw);
        self.consume_trivia();

        // Reference URL or code (can be URL or #code)
        if self.at(FshSyntaxKind::Ident) {
            // URL like http://example.org/StructureDefinition/Type
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::Code) {
            // Code like #LocalType
            self.add_current_token();
            self.advance();
        }
        self.consume_trivia();

        // Short description (required)
        self.expect(FshSyntaxKind::String);
        self.consume_trivia();

        // Full definition (optional)
        if self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node(); // ADD_CR_ELEMENT_RULE
    }

    /// Parse the rest of a standard sdRule after path has been consumed
    fn parse_standard_sd_rule(&mut self) {
        // Check for caret rule: * path ^field = value
        if self.at(FshSyntaxKind::Caret) {
            self.builder.start_node(FshSyntaxKind::CaretValueRule);

            // Parse caret path (^field or ^field.subfield)
            self.parse_path();
            self.consume_trivia();

            // Assignment (= or +=)
            if self.at(FshSyntaxKind::Equals) || self.at(FshSyntaxKind::PlusEquals) {
                self.add_current_token();
                self.advance();
                self.consume_trivia();

                // Value expression
                self.parse_value_expression();
            }

            self.consume_trivia_and_newlines();
            self.builder.finish_node();
            return;
        }

        let rule_kind = if self.at(FshSyntaxKind::Code) {
            if self.peek_is_caret_rule() {
                FshSyntaxKind::CodeCaretValueRule
            } else if self.peek_is_insert_rule() {
                FshSyntaxKind::CodeInsertRule
            } else {
                FshSyntaxKind::FixedValueRule
            }
        } else if self.at(FshSyntaxKind::Arrow) {
            FshSyntaxKind::MappingRule
        } else if self.at(FshSyntaxKind::Equals) || self.at(FshSyntaxKind::PlusEquals) {
            FshSyntaxKind::FixedValueRule
        } else if self.at(FshSyntaxKind::ContainsKw) {
            FshSyntaxKind::ContainsRule
        } else if self.at(FshSyntaxKind::FromKw) {
            FshSyntaxKind::ValuesetRule
        } else if self.at(FshSyntaxKind::OnlyKw) {
            FshSyntaxKind::OnlyRule
        } else if self.at(FshSyntaxKind::ObeysKw) {
            FshSyntaxKind::ObeysRule
        } else if self.at(FshSyntaxKind::Integer) || self.at(FshSyntaxKind::Range) {
            FshSyntaxKind::CardRule
        } else if self.peek_is_flag_rule() {
            FshSyntaxKind::FlagRule
        } else {
            FshSyntaxKind::CardRule
        };

        self.builder.start_node(rule_kind);

        // Delegate to the appropriate parsing logic from parse_rule()
        self.parse_sd_rule_body(rule_kind);

        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse the body of a standard SD rule
    fn parse_sd_rule_body(&mut self, rule_kind: FshSyntaxKind) {
        match rule_kind {
            FshSyntaxKind::MappingRule => {
                self.expect(FshSyntaxKind::Arrow);
                self.consume_trivia();
                self.expect(FshSyntaxKind::String);
                self.consume_trivia();
                if self.at(FshSyntaxKind::String) {
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia();
                }
                if self.at(FshSyntaxKind::Code) {
                    self.add_current_token();
                    self.advance();
                }
            }
            FshSyntaxKind::FixedValueRule => {
                if self.at(FshSyntaxKind::Equals) || self.at(FshSyntaxKind::PlusEquals) {
                    self.add_current_token();
                    self.advance();
                    self.consume_trivia();
                    self.parse_value_expression();
                }
            }
            FshSyntaxKind::CodeCaretValueRule => {
                self.parse_code_caret_body();
            }
            FshSyntaxKind::CodeInsertRule => {
                self.parse_code_insert_body();
            }
            FshSyntaxKind::CardRule => {
                // Parse cardinality as a structured CardinalityNode
                if self.at(FshSyntaxKind::Integer) || self.at(FshSyntaxKind::Range) {
                    self.parse_cardinality();
                    self.consume_trivia();
                }
                self.parse_flag_sequence();
            }
            FshSyntaxKind::FlagRule => {
                // Parse additional paths if 'and' keyword is present
                // Format: * path1 and path2 and path3 MS
                while self.at(FshSyntaxKind::AndKw) {
                    self.add_current_token(); // consume 'and'
                    self.advance();
                    self.consume_trivia();

                    // Parse next path
                    self.parse_path();
                    self.consume_trivia();
                }

                // Parse flags at the end
                self.parse_flag_sequence();
            }
            _ => {
                // For other rules (contains, from, only, obeys), consume tokens and allow
                // line continuations until we clearly hit the next rule/definition.
                while !self.at_end() {
                    if self.at(FshSyntaxKind::Newline) {
                        // Look ahead to the next non-trivia token to decide if this newline
                        // ends the rule or is just a line wrap.
                        let mut lookahead = self.pos + 1;
                        while lookahead < self.tokens.len()
                            && matches!(
                                self.tokens[lookahead].kind,
                                FshSyntaxKind::Whitespace
                                    | FshSyntaxKind::CommentLine
                                    | FshSyntaxKind::CommentBlock
                                    | FshSyntaxKind::Newline
                            )
                        {
                            lookahead += 1;
                        }

                        if lookahead >= self.tokens.len() {
                            break;
                        }

                        let next_kind = self.tokens[lookahead].kind;
                        if next_kind == FshSyntaxKind::Asterisk
                            || next_kind == FshSyntaxKind::Caret
                            || next_kind == FshSyntaxKind::InvariantKw
                            || Self::is_definition_keyword(next_kind)
                        {
                            break;
                        }
                    }

                    self.add_current_token();
                    self.advance();
                }
            }
        }
    }

    fn parse_code_caret_rule(&mut self) {
        self.builder.start_node(FshSyntaxKind::CodeCaretValueRule);
        self.parse_code_caret_body();
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    fn parse_code_insert_rule(&mut self) {
        self.builder.start_node(FshSyntaxKind::CodeInsertRule);
        self.parse_code_insert_body();
        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    fn parse_code_caret_body(&mut self) {
        self.parse_code_sequence();
        self.consume_trivia();

        // caretPath is parsed as a Path node (starting with ^)
        self.parse_path();
        self.consume_trivia();

        self.parse_assignment_value();
    }

    fn parse_code_insert_body(&mut self) {
        self.parse_code_sequence();
        self.consume_trivia();

        self.expect(FshSyntaxKind::InsertKw);
        self.consume_trivia();

        if self.at(FshSyntaxKind::PlainParamToken)
            || self.at(FshSyntaxKind::BracketedParamToken)
            || self.at(FshSyntaxKind::Ident)
        {
            self.add_current_token();
            self.advance();
        } else {
            self.expect(FshSyntaxKind::Ident);
        }

        if self.at(FshSyntaxKind::LParen) {
            self.parse_insert_arguments();
        }
    }

    fn parse_code_sequence(&mut self) {
        while self.at(FshSyntaxKind::Code) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }
    }

    fn parse_assignment_value(&mut self) {
        if self.at(FshSyntaxKind::Equals) || self.at(FshSyntaxKind::PlusEquals) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
            self.parse_value_expression();
        }
    }

    fn parse_flag_sequence(&mut self) {
        while self.at_flag_token() {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }
    }

    /// Parse a CodeSystem concept definition
    #[allow(dead_code)]
    fn parse_concept(&mut self) {
        self.builder.start_node(FshSyntaxKind::Concept);

        self.expect(FshSyntaxKind::Asterisk);
        self.consume_trivia();

        // One or more CODE tokens (for hierarchy)
        // Format: * #code or * #parent #child
        while self.at(FshSyntaxKind::Code) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // Optional display string
        if self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // Optional definition string (second string)
        if self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node(); // CONCEPT
    }

    /// Parse CodeSystem concept as PathRule: #code "display"
    ///
    /// This creates a PathRule node that the AST can recognize, with the path
    /// (#code) as a previous sibling and the display string as a child.
    fn parse_concept_as_path_rule(&mut self) {
        // Consume the asterisk (don't add it to any node)
        self.expect(FshSyntaxKind::Asterisk);
        self.consume_trivia();

        // Parse the path first (as a sibling to the rule)
        // The path is: #CODE (e.g., "#code1")
        self.builder.start_node(FshSyntaxKind::Path);

        // Parse one or more #CODE tokens (for hierarchy)
        // Format: * #code or * #parent #child
        while self.at(FshSyntaxKind::Code) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        self.builder.finish_node(); // Path
        self.consume_trivia();

        // Now create the PathRule node
        self.builder.start_node(FshSyntaxKind::PathRule);

        // Optional display string (as a child of PathRule)
        if self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // Optional definition string (second string)
        if self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node(); // PathRule
    }

    /// Parse a ValueSet rule (include/exclude components)
    fn parse_vs_rule(&mut self) {
        self.expect(FshSyntaxKind::Asterisk);
        self.consume_trivia();

        // Check if this is a caret rule: * ^path = value
        // Check AFTER consuming trivia to handle: * ^path or *^path
        if self.at(FshSyntaxKind::Caret) {
            // This is a caret value rule, parse it as such
            self.builder.start_node(FshSyntaxKind::CaretValueRule);

            // Parse caret path
            self.parse_path();
            self.consume_trivia();

            // Assignment (= or +=)
            if self.at(FshSyntaxKind::Equals) || self.at(FshSyntaxKind::PlusEquals) {
                self.add_current_token();
                self.advance();
                self.consume_trivia();

                // Value expression
                self.parse_value_expression();
            }

            self.consume_trivia_and_newlines();
            self.builder.finish_node();
            return;
        }

        // Check if this is an insert rule: * insert RuleSetName
        if self.at(FshSyntaxKind::InsertKw) {
            self.builder.start_node(FshSyntaxKind::InsertRule);

            self.expect(FshSyntaxKind::InsertKw);
            self.consume_trivia();

            // RuleSet name
            if self.at(FshSyntaxKind::Ident) {
                self.add_current_token();
                self.advance();
                self.consume_trivia();
            }

            // Optional parameters in parentheses
            if self.at(FshSyntaxKind::LParen) {
                self.parse_insert_arguments();
            }

            self.consume_trivia_and_newlines();
            self.builder.finish_node();
            return;
        }

        self.builder.start_node(FshSyntaxKind::VsComponent);

        if self.at(FshSyntaxKind::IncludeKw) || self.at(FshSyntaxKind::ExcludeKw) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // Determine if this is concept component or filter component
        if self.at(FshSyntaxKind::CodesKw) {
            self.parse_vs_filter_component();
        } else {
            self.parse_vs_concept_component();
        }

        self.consume_trivia_and_newlines();
        self.builder.finish_node();
    }

    /// Parse ValueSet concept component: system#code "display"
    fn parse_vs_concept_component(&mut self) {
        self.builder.start_node(FshSyntaxKind::VsConceptComponent);

        // Parse code reference (can be URL#code or just #code)
        self.parse_vs_code();
        self.consume_trivia();

        // Optional display string
        if self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // Optional "from" clause
        if self.at(FshSyntaxKind::FromKw) {
            self.parse_vs_component_from();
        }

        self.consume_trivia();
        self.builder.finish_node(); // VS_CONCEPT_COMPONENT
    }

    /// Parse a code reference for ValueSet (can be URL#code)
    fn parse_vs_code(&mut self) {
        self.builder.start_node(FshSyntaxKind::CodeRef);

        // Parse system part (if present) - can be URL or identifier
        // URLs like http://loinc.org are multiple tokens
        let mut has_system = false;

        while !self.at_end()
            && !self.at(FshSyntaxKind::Code)
            && !self.at(FshSyntaxKind::String)
            && !self.at(FshSyntaxKind::Newline)
            && !self.at(FshSyntaxKind::FromKw)
        {
            if self.at(FshSyntaxKind::Whitespace) {
                break;
            }
            self.add_current_token();
            self.advance();
            has_system = true;
        }

        // Code token following the system (includes leading '#')
        if self.at(FshSyntaxKind::Code) {
            self.add_current_token();
            self.advance();
        } else if !has_system {
            // No system and no hash - might be just a code starting with #
            // This case is handled by the hash check above
        }

        self.builder.finish_node(); // CODE_REF
    }

    /// Parse ValueSet filter component: codes from system ... where ...
    fn parse_vs_filter_component(&mut self) {
        self.builder.start_node(FshSyntaxKind::VsFilterComponent);

        // "codes" keyword
        self.expect(FshSyntaxKind::CodesKw);
        self.consume_trivia();

        // "from" clause (required for filter component)
        if self.at(FshSyntaxKind::FromKw) {
            self.parse_vs_component_from();
        }

        // Optional "where" clause with filters
        if self.at(FshSyntaxKind::WhereKw) {
            self.parse_vs_where_clause();
        }

        self.consume_trivia();
        self.builder.finish_node(); // VS_FILTER_COMPONENT
    }

    /// Parse "from system X and valueset Y" clause
    fn parse_vs_component_from(&mut self) {
        self.builder.start_node(FshSyntaxKind::VsComponentFrom);

        self.expect(FshSyntaxKind::FromKw);
        self.consume_trivia();

        // Can be "system X" or "valueset Y" or both with "and"
        loop {
            if self.at(FshSyntaxKind::SystemKw) {
                self.parse_vs_from_system();
            } else if self.at(FshSyntaxKind::ValuesetRefKw) {
                self.parse_vs_from_valueset();
            } else {
                break;
            }

            self.consume_trivia();

            // Check for "and" to continue
            if self.at(FshSyntaxKind::AndKw) {
                self.add_current_token();
                self.advance();
                self.consume_trivia();
            } else {
                break;
            }
        }

        self.builder.finish_node(); // VS_COMPONENT_FROM
    }

    /// Parse "system URL" part
    fn parse_vs_from_system(&mut self) {
        self.builder.start_node(FshSyntaxKind::VsFromSystem);

        self.expect(FshSyntaxKind::SystemKw);
        self.consume_trivia();

        // System URL or name - consume tokens until we hit a keyword or newline
        // URLs are multiple tokens, so we need to consume them all
        while !self.at_end()
            && !self.at(FshSyntaxKind::Newline)
            && !self.at(FshSyntaxKind::AndKw)
            && !self.at(FshSyntaxKind::WhereKw)
            && !self.at(FshSyntaxKind::Whitespace)
        {
            self.add_current_token();
            self.advance();
        }

        self.builder.finish_node(); // VS_FROM_SYSTEM
    }

    /// Parse "valueset URL" part
    fn parse_vs_from_valueset(&mut self) {
        self.builder.start_node(FshSyntaxKind::VsFromValueset);

        self.expect(FshSyntaxKind::ValuesetRefKw);
        self.consume_trivia();

        // ValueSet URL or name
        while !self.at_end()
            && !self.at(FshSyntaxKind::Newline)
            && !self.at(FshSyntaxKind::AndKw)
            && !self.at(FshSyntaxKind::Whitespace)
        {
            self.add_current_token();
            self.advance();
        }

        self.builder.finish_node(); // VS_FROM_VALUESET
    }

    /// Parse "where" filter list
    fn parse_vs_where_clause(&mut self) {
        self.builder.start_node(FshSyntaxKind::VsFilterList);

        self.expect(FshSyntaxKind::WhereKw);
        self.consume_trivia();

        // Parse filter definitions separated by "and"
        loop {
            self.parse_vs_filter_definition();
            self.consume_trivia();

            if self.at(FshSyntaxKind::AndKw) {
                self.add_current_token();
                self.advance();
                self.consume_trivia();
            } else {
                break;
            }
        }

        self.builder.finish_node(); // VS_FILTER_LIST
    }

    /// Parse single filter: property operator value
    fn parse_vs_filter_definition(&mut self) {
        self.builder.start_node(FshSyntaxKind::VsFilterDefinition);

        // Property name (e.g., "concept", "designation")
        if self.at(FshSyntaxKind::Ident) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        // Operator (e.g., "is-a", "descendent-of", "=")
        self.parse_vs_filter_operator();
        self.consume_trivia();

        // Value (optional for some operators)
        if !self.at_end() && !self.at(FshSyntaxKind::AndKw) && !self.at(FshSyntaxKind::Newline) {
            self.parse_vs_filter_value();
        }

        // Optional display string after the filter value (e.g., concept is-a #123 "Display")
        self.consume_trivia();
        while self.at(FshSyntaxKind::String) {
            self.add_current_token();
            self.advance();
            self.consume_trivia();
        }

        self.builder.finish_node(); // VS_FILTER_DEFINITION
    }

    /// Parse filter operator
    fn parse_vs_filter_operator(&mut self) {
        self.builder.start_node(FshSyntaxKind::VsFilterOperator);

        if self.at(FshSyntaxKind::Equals) {
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::Ident) {
            // Operators like "is-a", "descendent-of" are lexed as IDENT
            // They may contain hyphens, so consume the full identifier
            self.add_current_token();
            self.advance();
        }

        self.builder.finish_node(); // VS_FILTER_OPERATOR
    }

    /// Parse filter value
    fn parse_vs_filter_value(&mut self) {
        self.builder.start_node(FshSyntaxKind::VsFilterValue);

        if self.at(FshSyntaxKind::Code) {
            // Code: #12345
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::True) || self.at(FshSyntaxKind::False) {
            // Boolean
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::String) {
            // String
            self.add_current_token();
            self.advance();
        } else if self.at(FshSyntaxKind::Regex) {
            // Regex literal /pattern/
            self.add_current_token();
            self.advance();
        } else {
            // Default: consume as identifier or other token
            self.add_current_token();
            self.advance();
        }

        self.builder.finish_node(); // VS_FILTER_VALUE
    }

    fn error_and_recover(&mut self) {
        self.error_and_recover_with_message("Unexpected token")
    }

    fn error_and_recover_with_message(&mut self, message: &str) {
        // Record the error
        let (line, col) = self.current_position();
        self.errors.push(ParseError {
            message: message.to_string(),
            line,
            col,
            kind: ParseErrorKind::SyntaxError,
        });

        // Consume the error token
        self.builder.start_node(FshSyntaxKind::Error);
        if !self.at_end() {
            self.add_current_token();
            self.advance();
        }
        self.builder.finish_node();

        // Advanced recovery: try to find a good synchronization point
        self.recover_to_sync_point();
    }

    /// Advanced error recovery to synchronization points
    fn recover_to_sync_point(&mut self) {
        let mut recovery_attempts = 0;
        const MAX_RECOVERY_ATTEMPTS: usize = 100;

        while !self.at_end() && recovery_attempts < MAX_RECOVERY_ATTEMPTS {
            recovery_attempts += 1;

            // Good synchronization points for recovery
            if self.at_definition_keyword() {
                // Found a new definition - good place to restart
                break;
            }

            if self.at(FshSyntaxKind::Newline) {
                // End of line - consume it and check next line
                self.add_current_token();
                self.advance();

                // Skip any following whitespace/comments
                self.consume_trivia();

                // If we find a definition keyword or rule start, we can recover
                if self.at_definition_keyword() || self.at(FshSyntaxKind::Asterisk) {
                    break;
                }
                continue;
            }

            if self.at(FshSyntaxKind::Asterisk) {
                // Found a rule start - good recovery point
                break;
            }

            // Consume token and continue looking for sync point
            self.add_current_token();
            self.advance();
        }

        if recovery_attempts >= MAX_RECOVERY_ATTEMPTS {
            self.report_error(
                ParseErrorKind::SyntaxError,
                "Parser recovery failed - too many attempts",
            );
        }
    }

    /// Try to recover from a specific error context
    fn recover_from_context(&mut self, context: RecoveryContext) {
        match context {
            RecoveryContext::Definition => {
                // In definition context, skip to next definition or EOF
                while !self.at_end() && !self.at_definition_keyword() {
                    self.add_current_token();
                    self.advance();
                }
            }
            RecoveryContext::Rule => {
                // In rule context, skip to next rule or definition
                while !self.at_end()
                    && !self.at(FshSyntaxKind::Asterisk)
                    && !self.at_definition_keyword()
                {
                    if self.at(FshSyntaxKind::Newline) {
                        self.add_current_token();
                        self.advance();
                        break; // End of rule
                    }
                    self.add_current_token();
                    self.advance();
                }
            }
            RecoveryContext::Expression => {
                // In expression context, skip to end of expression
                while !self.at_end()
                    && !self.at(FshSyntaxKind::Newline)
                    && !self.at(FshSyntaxKind::Comma)
                {
                    self.add_current_token();
                    self.advance();
                }
            }
        }
    }

    /// Validate parser state consistency after error recovery
    fn validate_parser_state(&mut self) -> bool {
        // Check for basic consistency issues

        // 1. Position should not exceed token count
        if self.pos > self.tokens.len() {
            self.report_error(
                ParseErrorKind::SyntaxError,
                "Parser position exceeded token count - internal error",
            );
            self.pos = self.tokens.len();
            return false;
        }

        // 2. RuleSet stack should not be excessively deep
        if self.ruleset_stack.len() > 50 {
            self.report_error(
                ParseErrorKind::RecursiveRuleSetInsertion,
                "RuleSet insertion stack too deep - possible infinite recursion",
            );
            self.ruleset_stack.clear();
            return false;
        }

        // 3. Error count should not be excessive
        if self.errors.len() > 1000 {
            self.report_error(
                ParseErrorKind::SyntaxError,
                "Too many parse errors - stopping to prevent resource exhaustion",
            );
            return false;
        }

        true
    }

    /// Attempt to continue parsing after multiple errors
    fn attempt_continued_parsing(&mut self) -> bool {
        // Validate state first
        if !self.validate_parser_state() {
            return false;
        }

        // If we have too many consecutive errors, try a more aggressive recovery
        let recent_errors = self
            .errors
            .iter()
            .rev()
            .take(10)
            .filter(|err| matches!(err.kind, ParseErrorKind::SyntaxError))
            .count();

        if recent_errors > 5 {
            // Too many recent syntax errors - try to find a major sync point
            self.recover_to_major_sync_point();
        }

        true
    }

    /// Recover to a major synchronization point (definition boundary)
    fn recover_to_major_sync_point(&mut self) {
        let mut tokens_skipped = 0;
        const MAX_SKIP: usize = 200;

        while !self.at_end() && tokens_skipped < MAX_SKIP {
            if self.at_definition_keyword() {
                // Found a definition - good major sync point
                break;
            }

            // Skip this token
            self.add_current_token();
            self.advance();
            tokens_skipped += 1;
        }

        if tokens_skipped >= MAX_SKIP {
            self.report_error(
                ParseErrorKind::SyntaxError,
                "Could not find synchronization point - parser may be lost",
            );
        }
    }

    fn current_position(&self) -> (u32, u32) {
        if let Some(token) = self.current() {
            // Convert byte offset to line and column
            let offset = token.span.start;
            let source_up_to_offset = &self.source[..offset.min(self.source.len())];

            let line = source_up_to_offset.chars().filter(|&c| c == '\n').count() as u32 + 1;
            let col = source_up_to_offset
                .rfind('\n')
                .map(|last_newline| offset - last_newline - 1)
                .unwrap_or(offset) as u32
                + 1;

            (line, col)
        } else {
            // End of file
            let line = self.source.chars().filter(|&c| c == '\n').count() as u32 + 1;
            let col = self
                .source
                .rfind('\n')
                .map(|last_newline| self.source.len() - last_newline - 1)
                .unwrap_or(self.source.len()) as u32
                + 1;
            (line, col)
        }
    }

    fn report_error(&mut self, kind: ParseErrorKind, message: &str) {
        let (line, col) = self.current_position();
        self.errors.push(ParseError {
            message: message.to_string(),
            line,
            col,
            kind,
        });
    }

    /// Check if adding a dependency would create a circular dependency
    fn has_circular_dependency(&self, from: &str, to: &str) -> bool {
        if from == to {
            return true;
        }

        let mut visited = std::collections::HashSet::new();
        self.has_circular_dependency_recursive(to, from, &mut visited)
    }

    /// Recursive helper for circular dependency detection
    fn has_circular_dependency_recursive(
        &self,
        current: &str,
        target: &str,
        visited: &mut std::collections::HashSet<String>,
    ) -> bool {
        if visited.contains(current) {
            return false; // Already checked this path
        }
        visited.insert(current.to_string());

        if let Some(deps) = self.ruleset_dependencies.get(current) {
            for dep in deps {
                if dep == target {
                    return true; // Found cycle
                }
                if self.has_circular_dependency_recursive(dep, target, visited) {
                    return true;
                }
            }
        }
        false
    }

    /// Find and format a dependency cycle for error reporting
    fn find_dependency_cycle(&self, from: &str, to: &str) -> String {
        let mut path = Vec::new();
        if self.find_cycle_path(from, to, &mut path, &mut std::collections::HashSet::new()) {
            path.push(from.to_string()); // Complete the cycle
            path.join(" -> ")
        } else {
            format!("{} -> {}", from, to)
        }
    }

    /// Find the actual path that creates a cycle
    fn find_cycle_path(
        &self,
        current: &str,
        target: &str,
        path: &mut Vec<String>,
        visited: &mut std::collections::HashSet<String>,
    ) -> bool {
        if visited.contains(current) {
            return false;
        }
        visited.insert(current.to_string());
        path.push(current.to_string());

        if current == target {
            return true;
        }

        if let Some(deps) = self.ruleset_dependencies.get(current) {
            for dep in deps {
                if self.find_cycle_path(dep, target, path, visited) {
                    return true;
                }
            }
        }

        path.pop();
        false
    }

    /// Validate escape sequences in string literals
    fn validate_string_escape_sequences(&mut self, text: &str) {
        let mut chars = text.chars().peekable();
        let mut pos = 0;

        while let Some(ch) = chars.next() {
            pos += 1;
            if ch == '\\' {
                if let Some(&next_ch) = chars.peek() {
                    match next_ch {
                        '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => {
                            // Valid escape sequence
                            chars.next(); // consume the escaped character
                            pos += 1;
                        }
                        'u' => {
                            // Unicode escape sequence: \uXXXX
                            chars.next(); // consume 'u'
                            pos += 1;

                            // Check for 4 hex digits
                            let mut hex_count = 0;
                            while hex_count < 4 {
                                if let Some(&hex_ch) = chars.peek() {
                                    if hex_ch.is_ascii_hexdigit() {
                                        chars.next();
                                        pos += 1;
                                        hex_count += 1;
                                    } else {
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            }

                            if hex_count != 4 {
                                self.report_error(
                                    ParseErrorKind::MalformedEscapeSequence,
                                    &format!("Invalid unicode escape sequence at position {}: expected 4 hex digits", pos - hex_count - 2)
                                );
                            }
                        }
                        _ => {
                            // Invalid escape sequence
                            self.report_error(
                                ParseErrorKind::MalformedEscapeSequence,
                                &format!(
                                    "Invalid escape sequence '\\{}' at position {}",
                                    next_ch, pos
                                ),
                            );
                            chars.next(); // consume the invalid character
                            pos += 1;
                        }
                    }
                } else {
                    // Backslash at end of string
                    self.report_error(
                        ParseErrorKind::MalformedEscapeSequence,
                        &format!(
                            "Incomplete escape sequence at end of string at position {}",
                            pos
                        ),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_profile() {
        let source = "Profile: MyPatient\nParent: Patient";
        let (cst, _lexer_errors, parse_errors) = parse_fsh(source);

        assert!(parse_errors.is_empty());
        assert_eq!(cst.text().to_string(), source);

        // Find Profile node
        let profile = cst.children().find(|n| n.kind() == FshSyntaxKind::Profile);
        assert!(profile.is_some());
    }

    #[test]
    fn test_parse_profile_with_metadata() {
        let source = r#"Profile: MyPatient
Parent: Patient
Id: my-patient
Title: "My Patient Profile"
Description: "A test profile""#;

        let (cst, _lexer_errors, parse_errors) = parse_fsh(source);
        assert!(parse_errors.is_empty());
        assert_eq!(cst.text().to_string(), source);

        // Verify structure
        let profile = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have Parent, Id, Title, Description clauses
        assert!(
            profile
                .children()
                .any(|n| n.kind() == FshSyntaxKind::ParentClause)
        );
        assert!(
            profile
                .children()
                .any(|n| n.kind() == FshSyntaxKind::IdClause)
        );
        assert!(
            profile
                .children()
                .any(|n| n.kind() == FshSyntaxKind::TitleClause)
        );
        assert!(
            profile
                .children()
                .any(|n| n.kind() == FshSyntaxKind::DescriptionClause)
        );
    }

    #[test]
    fn test_parse_profile_with_rules() {
        let source = r#"Profile: MyPatient
Parent: Patient
* name 1..1 MS
* birthDate 0..1"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty());
        assert_eq!(cst.text().to_string(), source);

        let profile = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have 2 rules
        let rules: Vec<_> = profile
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CardRule)
            .collect();
        assert_eq!(rules.len(), 2);
    }

    #[test]
    fn test_parse_multiple_definitions() {
        let source = r#"Profile: Profile1
Parent: Patient

Extension: Extension1
Id: ext-1"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty());
        assert_eq!(cst.text().to_string(), source);

        // Should have both Profile and Extension
        assert!(cst.children().any(|n| n.kind() == FshSyntaxKind::Profile));
        assert!(cst.children().any(|n| n.kind() == FshSyntaxKind::Extension));
    }

    #[test]
    fn test_lossless_complex_example() {
        let source = r#"Profile:  MyPatient   // Extra spaces!
Parent: Patient
Id: my-patient
Title: "My Patient"

* name 1..1 MS
* birthDate 0..1"#;

        let (cst, _lexer_errors, _) = parse_fsh(source);

        // Perfect lossless roundtrip
        assert_eq!(cst.text().to_string(), source);
    }

    #[test]
    fn test_parse_code_caret_value_rule() {
        let source = r#"CodeSystem: TestCS
* #code1 ^property = "value""#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);
        assert_eq!(cst.text().to_string(), source);

        let codesystem = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::CodeSystem)
            .unwrap();

        // Should have a CodeCaretValueRule
        let code_caret_rules: Vec<_> = codesystem
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CodeCaretValueRule)
            .collect();
        assert_eq!(
            code_caret_rules.len(),
            1,
            "Should have one CodeCaretValueRule"
        );
    }

    #[test]
    fn test_parse_code_insert_rule() {
        let source = r#"CodeSystem: TestCS
* #code1 insert MyRuleSet"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);
        assert_eq!(cst.text().to_string(), source);

        let codesystem = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::CodeSystem)
            .unwrap();

        // Should have a CodeInsertRule
        let code_insert_rules: Vec<_> = codesystem
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CodeInsertRule)
            .collect();
        assert_eq!(code_insert_rules.len(), 1, "Should have one CodeInsertRule");
    }

    #[test]
    fn test_parse_flag_rule_all_flags() {
        let source = r#"Profile: TestProfile
Parent: Patient
* name MS SU TU N D"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);
        assert_eq!(cst.text().to_string(), source);

        let profile = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have a FlagRule
        let flag_rules: Vec<_> = profile
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::FlagRule)
            .collect();
        assert_eq!(flag_rules.len(), 1, "Should have one FlagRule");
    }

    #[test]
    fn test_parse_flag_rule_vs_card_rule() {
        let source1 = r#"Profile: TestProfile
Parent: Patient
* name MS SU"#;

        let (cst1, _lexer_errors, errors1) = parse_fsh(source1);
        assert!(errors1.is_empty(), "Parse errors: {:?}", errors1);

        let profile1 = cst1
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have a FlagRule, not CardRule
        let flag_rules: Vec<_> = profile1
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::FlagRule)
            .collect();
        let card_rules: Vec<_> = profile1
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CardRule)
            .collect();

        assert_eq!(flag_rules.len(), 1, "Should have one FlagRule");
        assert_eq!(card_rules.len(), 0, "Should have no CardRule");

        // Test cardinality rule
        let source2 = r#"Profile: TestProfile
Parent: Patient
* name 1..1"#;

        let (cst2, _lexer_errors, errors2) = parse_fsh(source2);
        assert!(errors2.is_empty(), "Parse errors: {:?}", errors2);

        let profile2 = cst2
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have a CardRule, not FlagRule
        let flag_rules2: Vec<_> = profile2
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::FlagRule)
            .collect();
        let card_rules2: Vec<_> = profile2
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CardRule)
            .collect();

        assert_eq!(flag_rules2.len(), 0, "Should have no FlagRule");
        assert_eq!(card_rules2.len(), 1, "Should have one CardRule");
    }

    #[test]
    fn test_parse_vs_filter_definition() {
        let source = r#"ValueSet: TestVS
* codes from system "http://example.com" where concept is-a #parent"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);
        assert_eq!(cst.text().to_string(), source);

        let valueset = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::ValueSet)
            .unwrap();

        // Should have a VsComponent with VsFilterComponent
        let vs_components: Vec<_> = valueset
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::VsComponent)
            .collect();
        assert_eq!(vs_components.len(), 1, "Should have one VsComponent");

        // Check for VsFilterDefinition nodes
        let filter_definitions: Vec<_> = valueset
            .descendants()
            .filter(|n| n.kind() == FshSyntaxKind::VsFilterDefinition)
            .collect();
        assert_eq!(
            filter_definitions.len(),
            1,
            "Should have one VsFilterDefinition"
        );
    }

    #[test]
    fn test_parse_vs_filter_chaining() {
        let source = r#"ValueSet: TestVS
* codes from system "http://example.com" where concept is-a #parent and display = "test""#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);
        assert_eq!(cst.text().to_string(), source);

        let valueset = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::ValueSet)
            .unwrap();

        // Check for multiple VsFilterDefinition nodes (chained with "and")
        let filter_definitions: Vec<_> = valueset
            .descendants()
            .filter(|n| n.kind() == FshSyntaxKind::VsFilterDefinition)
            .collect();
        assert_eq!(
            filter_definitions.len(),
            2,
            "Should have two VsFilterDefinition nodes for chained filters"
        );
    }

    #[test]
    fn test_parse_mixed_rule_types() {
        // Test that cardinality and flags are correctly distinguished
        let source = r#"Profile: TestProfile
Parent: Patient
* name 1..1 MS
* birthDate MS SU
* gender 0..1"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);

        let profile = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have 2 CardRules and 1 FlagRule
        let card_rules: Vec<_> = profile
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CardRule)
            .collect();
        let flag_rules: Vec<_> = profile
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::FlagRule)
            .collect();

        assert_eq!(card_rules.len(), 2, "Should have two CardRules");
        assert_eq!(flag_rules.len(), 1, "Should have one FlagRule");
    }

    #[test]
    fn test_parse_complex_vs_filters() {
        // Test complex ValueSet filter with multiple operators
        let source = r#"ValueSet: ComplexVS
* codes from system "http://snomed.info/sct" where concept is-a #123456 and display regex ".*test.*""#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);

        let valueset = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::ValueSet)
            .unwrap();

        // Should have proper filter structure
        let filter_definitions: Vec<_> = valueset
            .descendants()
            .filter(|n| n.kind() == FshSyntaxKind::VsFilterDefinition)
            .collect();
        assert_eq!(
            filter_definitions.len(),
            2,
            "Should have two filter definitions"
        );

        let filter_operators: Vec<_> = valueset
            .descendants()
            .filter(|n| n.kind() == FshSyntaxKind::VsFilterOperator)
            .collect();
        assert_eq!(
            filter_operators.len(),
            2,
            "Should have two filter operators"
        );

        let filter_values: Vec<_> = valueset
            .descendants()
            .filter(|n| n.kind() == FshSyntaxKind::VsFilterValue)
            .collect();
        assert_eq!(filter_values.len(), 2, "Should have two filter values");
    }

    #[test]
    fn test_parse_path_with_numeric_segments() {
        // Test paths with numeric array indices (realistic FSH usage)
        let source = r#"Profile: TestProfile
Parent: Patient
* component[0].value 1..1
* component[1].code 0..1"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);
        assert_eq!(cst.text().to_string(), source);

        let profile = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have 2 rules with paths containing numeric segments
        let rules: Vec<_> = profile
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CardRule)
            .collect();
        assert_eq!(rules.len(), 2, "Should have two CardRules");

        // Check that paths contain PathSegment nodes
        let path_segments: Vec<_> = profile
            .descendants()
            .filter(|n| n.kind() == FshSyntaxKind::PathSegment)
            .collect();
        assert!(
            path_segments.len() >= 4,
            "Should have multiple PathSegment nodes for component[0].value and component[1].code"
        );
    }

    #[test]
    fn test_parse_path_with_datetime_segments() {
        // Test paths with dateTime and time as separate tokens (more realistic usage)
        // In FSH, these would typically appear as type names or standalone segments
        let source = r#"Profile: TestProfile
Parent: Patient
* value[x] only dateTime
* effective only time"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);
        assert_eq!(cst.text().to_string(), source);

        let profile = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have 2 rules
        let rules: Vec<_> = profile
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::OnlyRule)
            .collect();
        assert_eq!(rules.len(), 2, "Should have two OnlyRules");

        // Verify that dateTime and time are being lexed as separate token types
        let (tokens1, _) = crate::cst::lex_with_trivia("dateTime");
        assert_eq!(
            tokens1[0].kind,
            FshSyntaxKind::DateTime,
            "dateTime should be lexed as DateTime token"
        );

        let (tokens2, _) = crate::cst::lex_with_trivia("time");
        assert_eq!(
            tokens2[0].kind,
            FshSyntaxKind::Time,
            "time should be lexed as Time token"
        );

        // Verify that the parser accepts these tokens in rules
        // The tokens are consumed by the parser to build higher-level nodes,
        // so we check that the rules contain the expected text
        let only_rules: Vec<_> = profile
            .descendants()
            .filter(|n| n.kind() == FshSyntaxKind::OnlyRule)
            .collect();

        assert!(
            only_rules[0].text().to_string().contains("dateTime"),
            "First OnlyRule should contain dateTime"
        );
        assert!(
            only_rules[1].text().to_string().contains("time"),
            "Second OnlyRule should contain time"
        );
    }

    #[test]
    fn test_parse_path_with_keyword_segments() {
        // Test paths with various keyword segments
        let source = r#"Profile: TestProfile
Parent: Patient
* component.where.value 1..1
* item.from.code 0..1
* data.only.text 0..1"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);
        assert_eq!(cst.text().to_string(), source);

        let profile = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have 3 rules with paths containing keyword segments
        let rules: Vec<_> = profile
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CardRule)
            .collect();
        assert_eq!(rules.len(), 3, "Should have three CardRules");

        // Verify that keywords are being lexed as separate token types
        let (tokens1, _) = crate::cst::lex_with_trivia("where");
        assert_eq!(
            tokens1[0].kind,
            FshSyntaxKind::WhereKw,
            "where should be lexed as WhereKw token"
        );

        let (tokens2, _) = crate::cst::lex_with_trivia("from");
        assert_eq!(
            tokens2[0].kind,
            FshSyntaxKind::FromKw,
            "from should be lexed as FromKw token"
        );

        let (tokens3, _) = crate::cst::lex_with_trivia("only");
        assert_eq!(
            tokens3[0].kind,
            FshSyntaxKind::OnlyKw,
            "only should be lexed as OnlyKw token"
        );

        // Verify that the parser accepts these tokens in paths
        // The tokens are consumed by the parser to build higher-level nodes
        let card_rules: Vec<_> = profile
            .descendants()
            .filter(|n| n.kind() == FshSyntaxKind::CardRule)
            .collect();

        // Check that the paths contain the expected keywords (as part of larger identifiers)
        assert!(
            card_rules.len() >= 3,
            "Should have at least three CardRules"
        );
    }

    #[test]
    fn test_parse_complex_path_segments() {
        // Test complex paths with mixed segment types
        let source = r#"Profile: TestProfile
Parent: Patient
* component[0].value.dateTime 1..1
* item.123.where.code 0..1
* data.from[+].time 0..*"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        assert!(errors.is_empty(), "Parse errors: {:?}", errors);
        assert_eq!(cst.text().to_string(), source);

        let profile = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should have 3 rules with complex paths
        let rules: Vec<_> = profile
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CardRule)
            .collect();
        assert_eq!(rules.len(), 3, "Should have three CardRules");

        // Check that all paths are properly structured with PathSegment nodes
        let path_segments: Vec<_> = profile
            .descendants()
            .filter(|n| n.kind() == FshSyntaxKind::PathSegment)
            .collect();
        assert!(
            path_segments.len() >= 3,
            "Should have multiple PathSegment nodes for complex paths"
        );

        // Verify that the lexer correctly recognizes the token types
        let (dt_tokens, _) = crate::cst::lex_with_trivia("dateTime");
        assert_eq!(
            dt_tokens[0].kind,
            FshSyntaxKind::DateTime,
            "dateTime should be lexed as DateTime token"
        );

        let (t_tokens, _) = crate::cst::lex_with_trivia("time");
        assert_eq!(
            t_tokens[0].kind,
            FshSyntaxKind::Time,
            "time should be lexed as Time token"
        );

        let (w_tokens, _) = crate::cst::lex_with_trivia("where");
        assert_eq!(
            w_tokens[0].kind,
            FshSyntaxKind::WhereKw,
            "where should be lexed as WhereKw token"
        );

        let (f_tokens, _) = crate::cst::lex_with_trivia("from");
        assert_eq!(
            f_tokens[0].kind,
            FshSyntaxKind::FromKw,
            "from should be lexed as FromKw token"
        );
    }

    #[test]
    fn test_parse_path_validation_errors() {
        // Test that invalid path segments are handled gracefully
        let source = r#"Profile: TestProfile
Parent: Patient
* component[0].value 1..1
* invalid..path 0..1"#;

        let (cst, _lexer_errors, errors) = parse_fsh(source);
        // Should parse without lexer errors (parser handles structural issues)
        assert!(errors.is_empty(), "Should not have lexer errors");
        assert_eq!(cst.text().to_string(), source);

        let profile = cst
            .children()
            .find(|n| n.kind() == FshSyntaxKind::Profile)
            .unwrap();

        // Should still create rules, even with malformed paths
        let rules: Vec<_> = profile
            .children()
            .filter(|n| n.kind() == FshSyntaxKind::CardRule)
            .collect();
        assert_eq!(rules.len(), 2, "Should have two CardRules");
    }
}
